//! Runbook files on a real disk.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use runbook::format::{parse, serialize};
use runbook::storage::runbooks::{
    Library, SaveResult, ensure_runbooks_dir, list_runbooks, resolve_runbook_path, slugify,
};
use runbook::types::{CellType, DiskState, Runbook, new_id};

const TEXT: &str =
    "---\ntitle: Notes # keep me\n---\n\nHello\n\n```bash {id=abc12345}\necho hi\n```\n";
const WELCOME: &str = include_str!("../src/storage/welcome.md");

struct Folder {
    root: PathBuf,
    dir: PathBuf,
    library: Library,
}

impl Folder {
    /// A runbooks folder with these files in it.
    fn new(files: &[(&str, &str)]) -> Self {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("rb-test-{}", new_id()));
        let dir = root.join("Runbooks");
        fs::create_dir_all(&dir).unwrap();
        for (name, text) in files {
            fs::write(dir.join(name), text).unwrap();
        }
        Self {
            library: Library::new(dir.clone()),
            root,
            dir,
        }
    }
    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.dir.join(name)).unwrap()
    }
    fn names(&self) -> Vec<String> {
        names(&self.dir)
    }
    fn read(&mut self, name: &str) -> Runbook {
        self.library.read(&self.dir.join(name)).unwrap()
    }
    fn chmod(&self, name: &str, mode: u32) {
        fs::set_permissions(self.dir.join(name), fs::Permissions::from_mode(mode)).unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn titled(runbook: &Runbook, title: &str) -> Runbook {
    Runbook {
        title: title.into(),
        ..runbook.clone()
    }
}

#[test]
fn only_files_directly_in_the_folder_are_runbooks() {
    let dir = Path::new("/home/u/Runbooks");
    let resolve = |path: &str| resolve_runbook_path(dir, Path::new(path));
    assert_eq!(resolve("/home/u/Runbooks/a.md").unwrap(), dir.join("a.md"));
    assert_eq!(
        resolve("/home/u/Runbooks/sub/../b.MD").unwrap(),
        dir.join("b.MD")
    );
    assert_eq!(
        resolve_runbook_path(Path::new("/"), Path::new("/a.md")).unwrap(),
        Path::new("/a.md")
    );
    for path in [
        "/home/u/other.md",
        "/home/u/Runbooks/../secrets.md",
        "/home/u/Runbooks-old/a.md",
        "/home/u/Runbooks",
        "/home/u/Runbooks/a.txt",
        "/home/u/Runbooks/sub/a.md",
        "/home/u/Runbooks/a.md/x.sh",
        "/home/u/Runbooks/a\0.md",
    ] {
        assert!(resolve(path).is_err(), "{path}");
    }
}

#[test]
fn seeds_an_empty_folder_once() {
    let folder = Folder::new(&[]);
    fs::remove_dir(&folder.dir).unwrap();
    ensure_runbooks_dir(&folder.dir).unwrap();
    assert_eq!(folder.names(), ["Welcome.md"]);
    assert_eq!(folder.text("Welcome.md"), WELCOME);
    fs::write(folder.dir.join("mine.md"), "Mine\n").unwrap();
    fs::remove_file(folder.dir.join("Welcome.md")).unwrap();
    ensure_runbooks_dir(&folder.dir).unwrap();
    assert_eq!(folder.names(), ["mine.md"]);
}

#[test]
fn the_welcome_runbook_is_in_saved_form() {
    let runbook = parse(WELCOME, Path::new("/runbooks/Welcome.md"));
    assert_eq!(serialize(&runbook), WELCOME);
    let shell: Vec<&str> = runbook
        .cells
        .iter()
        .filter(|cell| cell.kind == CellType::Shell)
        .map(|cell| cell.source.as_str())
        .collect();
    assert_eq!(
        shell,
        [
            "cd /tmp",
            "pwd",
            r#"echo -e "\e[32mgreen\e[0m, \e[33myellow\e[0m and \e[1;34mbold blue\e[0m""#
        ]
    );
}

#[test]
fn lists_runbooks_by_title() {
    let folder = Folder::new(&[
        ("zeta.md", "---\ntitle: Alpha\ntags: [x]\n---\n"),
        ("beta.md", "## Some **text**\n\n```bash\nls\n```\n"),
        ("item10.md", ""),
        ("item9.md", ""),
        ("notes.txt", ""),
        (".hidden.md", ""),
    ]);
    fs::create_dir(folder.dir.join("folder.md")).unwrap();
    symlink(folder.root.join("missing.md"), folder.dir.join("broken.md")).unwrap();
    symlink(
        folder.dir.join("folder.md"),
        folder.dir.join("folder-link.md"),
    )
    .unwrap();
    fs::write(folder.root.join("shared.md"), "---\ntitle: Shared\n---\n").unwrap();
    symlink(folder.root.join("shared.md"), folder.dir.join("shared.md")).unwrap();

    let list = list_runbooks(&folder.dir).unwrap();
    let titles: Vec<&str> = list.iter().map(|summary| summary.title.as_str()).collect();
    assert_eq!(titles, ["Alpha", "beta", "item9", "item10", "Shared"]);
    assert_eq!(
        (list[0].tags.as_slice(), &list[0].path),
        (&["x".to_owned()][..], &folder.dir.join("zeta.md"))
    );
    assert!(list[0].mtime > 0);
    assert_eq!(list[1].preview, "Some text");
}

#[test]
fn refuses_what_it_cannot_read_faithfully() {
    let mut folder = Folder::new(&[]);
    let latin1 = b"---\ntitle: Caf\xe9 cr\xe8me\n---\n";
    let cafe = folder.dir.join("cafe.md");
    fs::write(&cafe, latin1).unwrap();
    assert!(
        folder
            .library
            .read(&cafe)
            .unwrap_err()
            .contains("isn't UTF-8 text")
    );
    assert!(
        folder
            .library
            .rename(&cafe, "Other")
            .unwrap_err()
            .contains("isn't UTF-8 text")
    );
    assert_eq!(fs::read(&cafe).unwrap(), latin1);
    // Still listed, so it doesn't seem to vanish.
    assert_eq!(list_runbooks(&folder.dir).unwrap()[0].path, cafe);

    // Nor through a linked folder, or outside of it.
    fs::create_dir(folder.root.join("elsewhere")).unwrap();
    fs::write(folder.root.join("elsewhere/private.md"), "secret\n").unwrap();
    symlink(folder.root.join("elsewhere"), folder.dir.join("ext")).unwrap();
    assert!(
        folder
            .library
            .read(&folder.dir.join("ext/private.md"))
            .is_err()
    );
    assert!(
        folder
            .library
            .read(&folder.root.join("elsewhere/private.md"))
            .is_err()
    );
}

#[test]
fn saves_only_what_was_edited() {
    let mut folder = Folder::new(&[("notes.md", TEXT)]);
    let mut runbook = titled(&folder.read("notes.md"), "Renamed");
    runbook.cells[0].source = "Hello again".into();
    folder.chmod("notes.md", 0o600);
    // A link planted at a temp file's name isn't followed.
    let victim = folder.root.join("victim");
    fs::write(&victim, "untouched").unwrap();
    symlink(&victim, folder.dir.join("notes.md.tmp")).unwrap();

    assert_eq!(
        folder.library.save(&runbook, false).unwrap(),
        SaveResult::Saved
    );
    assert_eq!(
        folder.text("notes.md"),
        "---\ntitle: Renamed # keep me\n---\n\nHello again\n\n```bash {id=abc12345}\necho hi\n```\n"
    );
    assert_eq!(fs::read_to_string(victim).unwrap(), "untouched");
    let mode = fs::metadata(folder.dir.join("notes.md"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(
        folder
            .names()
            .iter()
            .all(|name| name.starts_with("notes.md"))
    );
}

#[test]
fn saves_through_links_inside_the_folder_only() {
    let mut folder = Folder::new(&[("real.md", TEXT)]);
    symlink(folder.dir.join("real.md"), folder.dir.join("linked.md")).unwrap();
    let runbook = titled(&folder.read("linked.md"), "Through the link");
    folder.library.save(&runbook, false).unwrap();
    assert!(folder.dir.join("linked.md").is_symlink());
    assert!(folder.text("real.md").contains("title: Through the link"));

    let outside = folder.root.join("outside.md");
    fs::write(&outside, TEXT).unwrap();
    symlink(&outside, folder.dir.join("out.md")).unwrap();
    let runbook = titled(&folder.read("out.md"), "Hijacked");
    assert!(
        folder
            .library
            .save(&runbook, false)
            .unwrap_err()
            .contains("outside")
    );
    assert!(
        folder
            .library
            .rename(&folder.dir.join("out.md"), "New")
            .unwrap_err()
            .contains("outside")
    );
    assert!(folder.dir.join("out.md").is_symlink());
    assert_eq!(fs::read_to_string(outside).unwrap(), TEXT);
}

#[test]
fn refuses_read_only_files() {
    let mut folder = Folder::new(&[("notes.md", TEXT)]);
    let runbook = titled(&folder.read("notes.md"), "Changed");
    folder.chmod("notes.md", 0o444);
    assert_eq!(
        folder.library.save(&runbook, false).unwrap_err(),
        "notes.md is read-only"
    );
    let error = folder.library.rename(&runbook.path, "New").unwrap_err();
    assert_eq!(error, "notes.md is read-only");
    assert_eq!(
        (folder.text("notes.md"), folder.names()),
        (TEXT.into(), vec!["notes.md".into()])
    );
}

#[test]
fn writes_over_outside_changes_only_when_forced() {
    let mut folder = Folder::new(&[("notes.md", TEXT)]);
    let mine = titled(&folder.read("notes.md"), "Mine");
    fs::write(&mine.path, "Edited in another editor\n").unwrap();
    assert_eq!(
        folder.library.check(&mine.path).unwrap(),
        DiskState::Changed
    );
    let refused = SaveResult::Refused(DiskState::Changed);
    assert_eq!(folder.library.save(&mine, false).unwrap(), refused);
    assert!(
        folder
            .library
            .rename(&mine.path, "New")
            .unwrap_err()
            .contains("changed outside Runbook")
    );
    assert_eq!(folder.text("notes.md"), "Edited in another editor\n");

    folder.library.save(&mine, true).unwrap();
    assert!(folder.text("notes.md").contains("title: Mine"));
    assert_eq!(folder.library.check(&mine.path).unwrap(), DiskState::Same);

    fs::remove_file(&mine.path).unwrap();
    let missing = SaveResult::Refused(DiskState::Missing);
    assert_eq!(folder.library.save(&mine, false).unwrap(), missing);
    assert!(folder.names().is_empty());
    folder.library.save(&mine, true).unwrap();
    assert_eq!(folder.names(), ["notes.md"]);

    // A file read again is known as it is now, and so are the app's own saves.
    fs::write(&mine.path, "Changed outside\n").unwrap();
    let again = folder.read("notes.md");
    for title in ["One", "Two"] {
        assert_eq!(
            folder.library.save(&titled(&again, title), false).unwrap(),
            SaveResult::Saved
        );
    }
}

#[test]
fn slugs_are_plain_file_names() {
    for (title, slug) in [
        ("Fix audio after update", "fix-audio-after-update"),
        ("  Crème brûlée: notes!  ", "creme-brulee-notes"),
        ("Ünïcödé — and (more)", "unicode-and-more"),
        ("Привет мир", "привет-мир"),
        ("2026/10 release", "2026-10-release"),
        ("!!!", "untitled"),
        ("ΟΔΟΣ 🅵 ok", "οδος-ok"),
        ("../../etc/passwd", "etc-passwd"),
    ] {
        assert_eq!(slugify(title), slug);
    }
    assert_eq!(slugify(&format!("{} b", "a".repeat(79))), "a".repeat(79));
}

#[test]
fn creates_runbooks_under_free_names() {
    let mut folder = Folder::new(&[("Notes.md", "keep me")]);
    let audio = folder.library.create("  Fix audio after update ").unwrap();
    assert_eq!(
        (audio.title.as_str(), audio.cells.len()),
        ("Fix audio after update", 0)
    );
    assert_eq!(audio.path, folder.dir.join("fix-audio-after-update.md"));
    assert_eq!(
        folder.text("fix-audio-after-update.md"),
        "---\ntitle: Fix audio after update\ntags: []\n---\n"
    );
    assert_eq!(
        folder.library.save(&audio, false).unwrap(),
        SaveResult::Saved
    );
    for name in ["notes-2.md", "notes-3.md"] {
        assert_eq!(
            folder.library.create("Notes").unwrap().path,
            folder.dir.join(name)
        );
    }
    assert_eq!(folder.text("Notes.md"), "keep me");
    assert!(
        folder
            .library
            .create("   ")
            .unwrap_err()
            .contains("needs a title")
    );
}

#[test]
fn renames_the_file_after_its_title() {
    let mut folder = Folder::new(&[
        (
            "old.md",
            "---\ntitle: Old # comment\ntags: [a]\n---\n\nBody\n",
        ),
        ("plain.md", "Body\n"),
        ("b.md", "other"),
        ("notes.md", "---\ntitle: notes\n---\n"),
        ("elsewhere.md", "---\ntitle: Linked\n---\n"),
    ]);
    let dir = folder.dir.clone();
    symlink(dir.join("elsewhere.md"), dir.join("linked.md")).unwrap();
    let mut rename =
        |from: &str, title: &str| folder.library.rename(&dir.join(from), title).unwrap().path;
    let read = |path: PathBuf| fs::read_to_string(path).unwrap();

    assert_eq!(rename("old.md", "Brand new"), dir.join("brand-new.md"));
    assert!(!dir.join("old.md").exists());
    assert_eq!(
        read(dir.join("brand-new.md")),
        "---\ntitle: Brand new # comment\ntags: [a]\n---\n\nBody\n"
    );
    let plain = rename("plain.md", "Plain notes");
    assert_eq!(
        read(plain),
        "---\ntitle: Plain notes\ntags: []\n---\n\nBody\n"
    );
    // Never over another runbook.
    assert_eq!(rename("brand-new.md", "B"), dir.join("b-2.md"));
    assert_eq!(read(dir.join("b.md")), "other");
    // In place when the name stays the same.
    assert_eq!(rename("notes.md", "Notes"), dir.join("notes.md"));
    assert_eq!(read(dir.join("notes.md")), "---\ntitle: Notes\n---\n");
    // A link stays a link.
    assert!(rename("linked.md", "Moved link").is_symlink());
    assert_eq!(
        read(dir.join("elsewhere.md")),
        "---\ntitle: Moved link\n---\n"
    );
    assert!(
        folder
            .library
            .rename(&dir.join("b.md"), " ")
            .unwrap_err()
            .contains("needs a title")
    );
}

#[test]
fn deletes_only_runbooks() {
    let mut folder = Folder::new(&[]);
    let mut trashed = Vec::new();
    let path = folder
        .library
        .delete(&folder.dir.join("sub/../a.md"), |path| {
            trashed.push(path.to_owned());
            Ok(())
        })
        .unwrap();
    assert_eq!(
        (trashed, path),
        (vec![folder.dir.join("a.md")], folder.dir.join("a.md"))
    );
    let refused = folder
        .library
        .delete(Path::new("/etc/hosts.md"), |_| panic!("trashed"));
    assert!(refused.is_err());
}
