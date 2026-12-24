//! settings.json: the runbooks folder and whether to check for updates.

use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::shell::manager::home_dir;
use crate::types::Settings;

pub fn default_settings() -> Settings {
    Settings {
        runbooks_dir: home_dir().join("Runbooks"),
        check_for_updates: true,
    }
}

/// Reads settings.json, falling back to defaults for anything missing or invalid. A missing
/// file is created with the defaults; a broken one is left alone so the user can fix it.
pub fn load_settings(file: &Path) -> io::Result<Settings> {
    let defaults = default_settings();
    let text = match std::fs::read(file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(file, to_text(&to_map(&defaults)))?;
            return Ok(defaults);
        }
        Err(error) => return Err(error),
    };
    let Ok(Value::Object(stored)) = serde_json::from_slice(&text) else {
        return Ok(defaults);
    };
    let dir = stored
        .get("runbooksDir")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    Ok(Settings {
        runbooks_dir: dir.unwrap_or(defaults.runbooks_dir),
        // Missing from settings files written before it existed: those keep checking.
        check_for_updates: stored
            .get("checkForUpdates")
            .and_then(Value::as_bool)
            .unwrap_or(defaults.check_for_updates),
    })
}

/// Writes the settings to settings.json atomically. Keys this version doesn't know (from a
/// newer one, or added by hand) are kept. A settings.json that is a symlink (to a dotfiles
/// repo, say) stays one: the write goes to the file it points to.
pub fn save_settings(file: &Path, settings: &Settings) -> io::Result<()> {
    let target = match file.canonicalize() {
        Ok(target) => target,
        Err(error) if error.kind() == io::ErrorKind::NotFound => file.to_owned(),
        Err(error) => return Err(error),
    };
    // Missing or broken: written fresh.
    let mut stored = std::fs::read(&target)
        .ok()
        .and_then(|text| serde_json::from_slice::<Map<String, Value>>(&text).ok())
        .unwrap_or_default();
    stored.extend(to_map(settings));
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_atomically(&target, to_text(&stored).as_bytes())
}

fn to_map(settings: &Settings) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(
        "runbooksDir".into(),
        json!(settings.runbooks_dir.to_string_lossy()),
    );
    map.insert("checkForUpdates".into(), json!(settings.check_for_updates));
    map
}

fn to_text(map: &Map<String, Value>) -> String {
    format!("{:#}\n", Value::Object(map.clone()))
}

/// Writes to `<target>.tmp`, then renames it over the file, so a crash mid-write never leaves
/// a half-written one. Keeps the file's permissions.
pub fn write_atomically(target: &Path, content: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mode = std::fs::metadata(target).map_or(0o644, |info| info.permissions().mode() & 0o777);
    let mut temp = target.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    let write = || {
        // Remove a leftover first, then create it anew: a symlink planted at the temp name must
        // never be followed, or the write would land on whatever it points to.
        remove_if_there(&temp)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temp)?
            .write_all(content)?;
        std::fs::rename(&temp, target)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

pub fn remove_if_there(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn setup() -> (TempDir, PathBuf) {
        let root = TempDir::new();
        fs::create_dir(root.join("userData")).unwrap();
        let file = root.join("userData/settings.json");
        (root, file)
    }
    fn stored(file: &Path) -> Value {
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    }
    fn changed() -> Settings {
        Settings {
            runbooks_dir: "/srv/runbooks".into(),
            check_for_updates: false,
        }
    }
    fn changed_json() -> Value {
        json!({ "runbooksDir": "/srv/runbooks", "checkForUpdates": false })
    }

    #[test]
    fn defaults_and_writes_the_file_when_it_is_missing() {
        let root = TempDir::new();
        let file = root.join("userData/settings.json");
        assert_eq!(load_settings(&file).unwrap(), default_settings());
        let dir = home_dir().join("Runbooks");
        assert_eq!(
            stored(&file),
            json!({ "runbooksDir": dir, "checkForUpdates": true })
        );
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            format!(
                "{{\n  \"runbooksDir\": \"{}\",\n  \"checkForUpdates\": true\n}}\n",
                dir.display()
            )
        );
    }

    #[test]
    fn reads_stored_settings_keeping_update_checks_on_unless_turned_off() {
        let (_root, file) = setup();
        for (check, expected) in [
            (json!({}), true),
            (json!({ "checkForUpdates": "no" }), true),
            (json!({ "checkForUpdates": false }), false),
        ] {
            let mut text = check;
            text["runbooksDir"] = json!("/srv/runbooks");
            fs::write(&file, text.to_string()).unwrap();
            let settings = load_settings(&file).unwrap();
            assert_eq!(settings.runbooks_dir, Path::new("/srv/runbooks"));
            assert_eq!(settings.check_for_updates, expected);
        }
    }

    #[test]
    fn falls_back_to_the_defaults_and_leaves_an_invalid_file_alone() {
        let (_root, file) = setup();
        for text in [
            "{ nope",
            "[]",
            r#"{"runbooksDir":"Runbooks"}"#,
            r#"{"runbooksDir":7}"#,
        ] {
            fs::write(&file, text).unwrap();
            assert_eq!(load_settings(&file).unwrap(), default_settings());
            assert_eq!(fs::read_to_string(&file).unwrap(), text);
        }
    }

    #[test]
    fn saves_settings_that_read_back_creating_the_folder() {
        let root = TempDir::new();
        let file = root.join("userData/settings.json");
        save_settings(&file, &changed()).unwrap();
        assert_eq!(stored(&file), changed_json());
        assert_eq!(load_settings(&file).unwrap(), changed());
        assert_eq!(fs::read_dir(root.join("userData")).unwrap().count(), 1);
    }

    #[test]
    fn keeps_unknown_keys_and_replaces_a_broken_file() {
        let (_root, file) = setup();
        fs::write(&file, r#"{"runbooksDir":"/old","theme":"night"}"#).unwrap();
        save_settings(&file, &changed()).unwrap();
        let mut expected = changed_json();
        expected["theme"] = json!("night");
        assert_eq!(stored(&file), expected);

        fs::write(&file, "{ nope").unwrap();
        save_settings(&file, &changed()).unwrap();
        assert_eq!(stored(&file), changed_json());
    }

    #[test]
    fn keeps_the_files_permissions() {
        let (_root, file) = setup();
        fs::write(&file, "{}").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        save_settings(&file, &changed()).unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn writes_through_a_symlinked_file_but_not_one_planted_at_the_temp_name() {
        let (root, file) = setup();
        let real = root.join("dotfiles.json");
        fs::write(&real, r#"{"runbooksDir":"/old"}"#).unwrap();
        symlink(&real, &file).unwrap();
        let victim = root.join("victim");
        fs::write(&victim, "untouched").unwrap();
        symlink(&victim, root.join("dotfiles.json.tmp")).unwrap();
        save_settings(&file, &changed()).unwrap();
        assert!(fs::symlink_metadata(&file).unwrap().is_symlink());
        assert_eq!(stored(&real), changed_json());
        assert_eq!(fs::read_to_string(&victim).unwrap(), "untouched");
    }
}
