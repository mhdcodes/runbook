//! The environment for user shells: the app's own, minus what a desktop launcher, a terminal
//! multiplexer or an AppImage adds.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// Removed by exact name.
const REMOVED: &[&str] = &[
    // Added by Electron and its tooling, when launched from an Electron app's terminal.
    "CHROME_DESKTOP",
    "FC_FONTATIONS",
    "NO_AT_BRIDGE",
    "GDK_BACKEND",
    // They let one window come forward: the app's.
    "XDG_ACTIVATION_TOKEN",
    "DESKTOP_STARTUP_ID",
    // They describe the terminal the app was started from, not the cell's.
    "TMUX",
    "TMUX_PANE",
    "STY",
    "WINDOW",
    "WINDOWID",
    "TERMCAP",
    "COLUMNS",
    "LINES",
    // Set by the AppImage runtime to describe the running image. They mean nothing to user
    // commands and would mislead anything launched from the shell that checks for them.
    "APPDIR",
    "APPIMAGE",
    "ARGV0",
    "OWD",
];

pub type Env = BTreeMap<String, String>;

/// The app's own environment. A variable that isn't UTF-8 is left out.
pub fn process_env() -> Env {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

pub fn build_shell_env(source: &Env) -> Env {
    // The launcher prepends entries inside its mount to PATH, LD_LIBRARY_PATH, XDG_DATA_DIRS,
    // GSETTINGS_SCHEMA_DIR and, depending on the AppRun, others (QT_PLUGIN_PATH, PYTHONPATH,
    // …). The mount is created fresh at launch, so nothing the user set can point into it:
    // every such entry is the launcher's, whichever variable it is in. Left in place,
    // LD_LIBRARY_PATH alone would make user commands load the AppImage's bundled libraries.
    let mount = source
        .contains_key("APPIMAGE")
        .then(|| source.get("APPDIR").and_then(|dir| mount_point(dir)))
        .flatten();

    let mut env = Env::new();
    for (name, value) in source {
        if REMOVED.contains(&name.as_str()) || name.starts_with("ELECTRON_") {
            continue;
        }
        let kept = match &mount {
            None => Some(value.clone()),
            Some(mount) => strip_entries_inside(value, mount),
        };
        if let Some(kept) = kept {
            env.insert(name.clone(), kept);
        }
    }
    env.insert("TERM".into(), "xterm-256color".into());
    env
}

fn mount_point(app_dir: &str) -> Option<PathBuf> {
    let dir = Path::new(app_dir);
    if !dir.is_absolute() {
        return None;
    }
    let dir = normalize(dir);
    (dir != Path::new("/")).then_some(dir)
}

/// `None` when every entry was inside the mount.
fn strip_entries_inside(value: &str, mount: &Path) -> Option<String> {
    let entries: Vec<&str> = value.split(':').collect();
    let kept: Vec<&str> = entries
        .iter()
        .copied()
        .filter(|entry| {
            let entry = Path::new(entry);
            !(entry.is_absolute() && normalize(entry).starts_with(mount))
        })
        .collect();
    if kept.len() == entries.len() {
        return Some(value.to_owned());
    }
    kept.iter()
        .any(|entry| !entry.is_empty())
        .then(|| kept.join(":"))
}

/// Resolves `.` and `..` and drops doubled and trailing slashes, without touching the disk.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs
            .iter()
            .map(|(name, value)| ((*name).into(), (*value).into()))
            .collect()
    }
    fn bare() -> Env {
        env(&[("TERM", "xterm-256color")])
    }

    #[test]
    fn removes_electron_and_terminal_variables() {
        let names = [
            "CHROME_DESKTOP",
            "FC_FONTATIONS",
            "NO_AT_BRIDGE",
            "GDK_BACKEND",
            "ELECTRON_RUN_AS_NODE",
            "ELECTRON_RENDERER_URL",
            "TMUX",
            "TMUX_PANE",
            "STY",
            "WINDOW",
            "WINDOWID",
            "TERMCAP",
            "COLUMNS",
            "LINES",
        ];
        let source: Vec<_> = names.iter().map(|name| (*name, "x")).collect();
        assert_eq!(build_shell_env(&env(&source)), bare());
    }

    #[test]
    fn leaves_unrelated_variables_untouched_and_sets_term() {
        let kept = [
            ("HOME", "/home/u"),
            ("PATH", "/usr/local/bin:/usr/bin"),
            ("LANG", "en_US.UTF-8"),
            ("LD_LIBRARY_PATH", "/opt/lib"),
            ("EMPTY", ""),
        ];
        let mut source = env(&kept);
        source.insert("TERM".into(), "dumb".into());
        let mut expected = env(&kept);
        expected.insert("TERM".into(), "xterm-256color".into());
        assert_eq!(build_shell_env(&source), expected);
    }

    #[test]
    fn removes_appimage_variables_even_when_not_running_from_one() {
        let source = env(&[("APPDIR", "/x"), ("ARGV0", "x"), ("OWD", "/home/u")]);
        assert_eq!(build_shell_env(&source), bare());
    }

    #[test]
    fn removes_what_brings_the_app_forward() {
        let source = env(&[("XDG_ACTIVATION_TOKEN", "a"), ("DESKTOP_STARTUP_ID", "b")]);
        assert_eq!(build_shell_env(&source), bare());
    }

    #[test]
    fn strips_appimage_variables_and_path_entries() {
        let source = env(&[
            ("APPIMAGE", "/home/u/Runbook.AppImage"),
            ("APPDIR", "/tmp/.mount_RunbooXYZ/"),
            ("ARGV0", "Runbook.AppImage"),
            ("OWD", "/home/u"),
            (
                "PATH",
                "/tmp/.mount_RunbooXYZ/usr/bin:/usr/local/bin:/tmp/.mount_RunbooXYZ:/usr/bin",
            ),
            ("LD_LIBRARY_PATH", "/tmp/.mount_RunbooXYZ/usr/lib"),
            (
                "XDG_DATA_DIRS",
                "/tmp/.mount_RunbooXYZ/usr/share:/usr/share",
            ),
            (
                "GSETTINGS_SCHEMA_DIR",
                "/tmp/.mount_RunbooXYZ/usr/share/glib-2.0/schemas",
            ),
            ("HOME", "/home/u"),
        ]);
        let expected = env(&[
            ("PATH", "/usr/local/bin:/usr/bin"),
            ("XDG_DATA_DIRS", "/usr/share"),
            ("HOME", "/home/u"),
            ("TERM", "xterm-256color"),
        ]);
        assert_eq!(build_shell_env(&source), expected);
    }

    #[test]
    fn keeps_entries_that_only_share_a_prefix_with_the_mount() {
        let source = env(&[
            ("APPIMAGE", "/a/R.AppImage"),
            ("APPDIR", "/tmp/.mount_R"),
            ("PATH", "/tmp/.mount_R/bin:/tmp/.mount_Rother/bin"),
        ]);
        assert_eq!(build_shell_env(&source)["PATH"], "/tmp/.mount_Rother/bin");
    }
}
