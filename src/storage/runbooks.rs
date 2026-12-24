//! Runbook storage: the files in the runbooks folder.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io::{self, ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use super::describe;
use super::settings::write_atomically;
use crate::format::preview::{is_letter_or_number, preview_of, take_utf16};
use crate::format::{parse, serialize};
use crate::shell::env::normalize;
use crate::types::{DiskState, LineEnding, Runbook, RunbookSummary};

pub const WELCOME_FILE: &str = "Welcome.md";
/// The sample runbook written to an empty runbooks folder on first launch.
pub const WELCOME_RUNBOOK: &str = include_str!("welcome.md");

/// Errors are messages, ready to be shown.
pub type Result<T> = std::result::Result<T, String>;

type Fingerprint = [u8; 32];

fn fingerprint(content: &[u8]) -> Fingerprint {
    Sha256::digest(content).into()
}

/// Creates the folder if it is missing, and seeds the Welcome runbook if it is empty.
pub fn ensure_runbooks_dir(dir: &Path) -> Result<()> {
    let prepare = || {
        std::fs::create_dir_all(dir)?;
        if std::fs::read_dir(dir)?.next().is_none() {
            write_new(&dir.join(WELCOME_FILE), WELCOME_RUNBOOK)?;
        }
        Ok(())
    };
    prepare().map_err(|error: io::Error| match error.kind() {
        ErrorKind::AlreadyExists | ErrorKind::NotADirectory => {
            format!("{} isn't a folder", dir.display())
        }
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            format!("Runbook can't write to {}", dir.display())
        }
        _ => describe(&error),
    })
}

/// Writes a file that must not exist yet.
fn write_new(path: &Path, text: &str) -> io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(text.as_bytes())
}

/// The .md files directly inside the folder, sorted by title. Files that can't be read are left
/// out rather than failing the whole list.
pub fn list_runbooks(dir: &Path) -> Result<Vec<RunbookSummary>> {
    let entries = std::fs::read_dir(dir)
        .map_err(|error| format!("Can't read {}: {}", dir.display(), describe(&error)))?;
    let mut summaries: Vec<RunbookSummary> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let path = dir.join(&name);
            if !is_runbook_name(&path) || name.as_bytes().starts_with(b".") {
                return None;
            }
            // Symlinks are followed; broken ones and folders fail the read.
            let info = std::fs::metadata(&path)
                .ok()
                .filter(|info| info.is_file())?;
            let bytes = std::fs::read(&path).ok()?;
            let runbook = parse(&String::from_utf8_lossy(&bytes), &path);
            let mtime = info.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
            Some(RunbookSummary {
                preview: preview_of(&runbook.cells),
                title: runbook.title,
                tags: runbook.tags,
                mtime: mtime.as_millis() as i64,
                path,
            })
        })
        .collect();
    sort_summaries(&mut summaries);
    Ok(summaries)
}

pub fn sort_summaries(summaries: &mut [RunbookSummary]) {
    summaries.sort_by(|a, b| {
        compare_text(&a.title, &b.title)
            .then_with(|| compare_text(&a.path.to_string_lossy(), &b.path.to_string_lossy()))
    });
}

/// Compares as people read: ignoring case and accents, with numbers by value (`item9` before
/// `item10`), and spaces and punctuation before digits before letters.
pub fn compare_text(a: &str, b: &str) -> Ordering {
    let fold = |text: &str| -> Vec<char> {
        text.nfkd()
            .filter(|c| !is_combining_mark(*c))
            .flat_map(char::to_lowercase)
            .collect()
    };
    let (a, b) = (fold(a), fold(b));
    let (mut a, mut b) = (&a[..], &b[..]);
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (x, rest_a) = take_number(a);
                let (y, rest_b) = take_number(b);
                let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
                if order.is_ne() {
                    return order;
                }
                (a, b) = (rest_a, rest_b);
            }
            (Some(x), Some(y)) => {
                let order = rank(*x).cmp(&rank(*y));
                if order.is_ne() {
                    return order;
                }
                (a, b) = (&a[1..], &b[1..]);
            }
        }
    }
}

fn rank(c: char) -> (u8, char) {
    let class = match c {
        c if c.is_whitespace() => 0,
        c if c.is_numeric() => 2,
        c if c.is_alphabetic() => 3,
        _ => 1,
    };
    (class, c)
}

/// The digits at the start, without leading zeros, and what follows.
fn take_number(text: &[char]) -> (&[char], &[char]) {
    let end = text
        .iter()
        .position(|c| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, rest) = text.split_at(end);
    let zeros = digits.iter().take_while(|c| **c == '0').count();
    (&digits[zeros..], rest)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveResult {
    Saved,
    /// The file changed or went away outside the app, so it wasn't written.
    Refused(DiskState),
}

/// The runbooks folder, and what each file held when this app last read or wrote it. The
/// window keeps a runbook as first read, so a file changed since by another editor, git or a
/// cell would be overwritten by the next save: instead, the save refuses. Files never read
/// here (only listed) aren't checked.
pub struct Library {
    dir: PathBuf,
    known: HashMap<PathBuf, Fingerprint>,
}

impl Library {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            known: HashMap::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Every path must point to a .md file directly inside the runbooks folder, the same ones
    /// `list_runbooks` shows: a deeper path could pass through a symlinked folder that leads
    /// anywhere on disk. Returns the resolved path.
    pub fn resolve(&self, path: &Path) -> Result<PathBuf> {
        resolve_runbook_path(&self.dir, path)
    }

    pub fn read(&mut self, path: &Path) -> Result<Runbook> {
        let path = self.resolve(path)?;
        let (text, bytes) = read_text(&path)?;
        self.known.insert(path.clone(), fingerprint(&bytes));
        Ok(parse(&text, &path))
    }

    /// How the file compares with what this app last read or wrote.
    pub fn check(&self, path: &Path) -> Result<DiskState> {
        let path = self.resolve(path)?;
        let Some(expected) = self.known.get(&path) else {
            return Ok(DiskState::Same);
        };
        match std::fs::read(&path) {
            Ok(bytes) if fingerprint(&bytes) == *expected => Ok(DiskState::Same),
            Ok(_) => Ok(DiskState::Changed),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(DiskState::Missing),
            Err(error) => Err(describe(&error)),
        }
    }

    /// Writes the runbook to its file atomically. A file changed or removed since this app last
    /// read or wrote it isn't written, unless `force`.
    pub fn save(&mut self, runbook: &Runbook, force: bool) -> Result<SaveResult> {
        let path = self.resolve(&runbook.path)?;
        if !force {
            let state = self.check(&path)?;
            if state != DiskState::Same {
                return Ok(SaveResult::Refused(state));
            }
        }
        self.write_known(&path, &serialize(runbook))?;
        Ok(SaveResult::Saved)
    }

    /// Creates an empty runbook named after its title, never overwriting a file.
    pub fn create(&mut self, title: &str) -> Result<Runbook> {
        let title = to_title(title)?;
        for name in self.free_names(&title, None)? {
            let runbook = Runbook {
                path: normalize(&self.dir).join(name),
                title: title.clone(),
                tags: Vec::new(),
                frontmatter_raw: None,
                line_ending: LineEnding::Lf,
                cells: Vec::new(),
            };
            let text = serialize(&runbook);
            match write_new(&runbook.path, &text) {
                Ok(()) => {
                    self.known
                        .insert(runbook.path.clone(), fingerprint(text.as_bytes()));
                    return Ok(runbook);
                }
                // The name was taken meanwhile: try the next one.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(describe(&error)),
            }
        }
        Err("No free file name for this title".into())
    }

    /// Gives the runbook a new title and a file named after it, keeping its contents. Returns
    /// it as written; the caller keeps its own cells (their IDs key the run state).
    pub fn rename(&mut self, path: &Path, new_title: &str) -> Result<Runbook> {
        let from = self.resolve(path)?;
        let title = to_title(new_title)?;
        let (text, bytes) = read_text(&from)?;
        // The window's copy is older than the file: the renamed file would mix the two.
        if self
            .known
            .get(&from)
            .is_some_and(|expected| *expected != fingerprint(&bytes))
        {
            return Err(format!(
                "{} changed outside Runbook. Reload it before renaming it.",
                name_of(&from)
            ));
        }
        let mut runbook = parse(&text, &from);
        // Before the file moves: a refused write must leave it where it was.
        self.write_target(&from)?;
        assert_writable(&from)?;
        let mut to = from.clone();
        for name in self.free_names(&title, Some(&from))? {
            let candidate = normalize(&self.dir).join(name);
            if candidate == from
                || move_without_replacing(&from, &candidate).map_err(|e| describe(&e))?
            {
                to = candidate;
                break;
            }
        }
        // Title and path change together: for a file without frontmatter, serialize() compares
        // the title with the file name.
        runbook.title = title;
        runbook.path = to.clone();
        if to != from {
            self.known.remove(&from);
        }
        self.write_known(&to, &serialize(&runbook))?;
        Ok(runbook)
    }

    /// Moves the runbook to the trash, with `trash`.
    pub fn delete(
        &mut self,
        path: &Path,
        trash: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<PathBuf> {
        let path = self.resolve(path)?;
        trash(&path)?;
        self.known.remove(&path);
        Ok(path)
    }

    /// File names for a title in the order to try them: `slug.md`, `slug-2.md`, … skipping
    /// names already in the folder, ignoring case like the list does. `own` is the runbook
    /// being renamed: its current name counts as free.
    fn free_names(&self, title: &str, own: Option<&Path>) -> Result<Vec<String>> {
        let own = own.map(name_of);
        let taken: HashSet<String> = std::fs::read_dir(&self.dir)
            .map_err(|error| describe(&error))?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| Some(name) != own.as_ref())
            .map(|name| name.to_lowercase())
            .collect();
        let slug = slugify(title);
        Ok((1..1000)
            .map(|n| {
                if n == 1 {
                    format!("{slug}.md")
                } else {
                    format!("{slug}-{n}.md")
                }
            })
            .filter(|name| !taken.contains(name))
            .take(20)
            .collect())
    }

    /// Writes the file and remembers what it now holds.
    fn write_known(&mut self, path: &Path, text: &str) -> Result<()> {
        let target = self.write_target(path)?;
        assert_writable(&target)?;
        write_atomically(&target, text.as_bytes()).map_err(|error| describe(&error))?;
        self.known
            .insert(path.to_owned(), fingerprint(text.as_bytes()));
        Ok(())
    }

    /// The file a write to `path` lands on. Renaming onto a symlink would replace the link with
    /// a plain file, so a write goes next to the file it points to; a file that doesn't exist
    /// yet is written where it is. A link leading out of the folder (say, one shipped by a
    /// cloned repo) must not make a save overwrite a file elsewhere on disk, such as
    /// ~/.bashrc, so it is refused.
    fn write_target(&self, path: &Path) -> Result<PathBuf> {
        let root = self.dir.canonicalize().map_err(|error| describe(&error))?;
        let target = path
            .canonicalize()
            .unwrap_or_else(|_| root.join(name_of(path)));
        if target.parent() != Some(&root) {
            return Err(format!(
                "{} is a link to a file outside the runbooks folder, so Runbook won't write to it",
                name_of(path)
            ));
        }
        Ok(target)
    }
}

pub fn resolve_runbook_path(dir: &Path, path: &Path) -> Result<PathBuf> {
    if path.as_os_str().as_bytes().contains(&0) {
        return Err("Invalid runbook path".into());
    }
    let root = normalize(dir);
    let resolved = normalize(&root.join(path));
    if resolved.parent() != Some(&root) || !is_runbook_name(&resolved) {
        return Err(format!(
            "Not a runbook in {}: {}",
            root.display(),
            path.display()
        ));
    }
    Ok(resolved)
}

fn is_runbook_name(path: &Path) -> bool {
    path.as_os_str()
        .as_bytes()
        .to_ascii_lowercase()
        .ends_with(b".md")
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// A runbook's text, refusing a file that isn't UTF-8: read leniently, its other bytes would be
/// replaced, and the next save would write those over the original. (The list still reads such
/// a file leniently: it only shows its title.)
fn read_text(path: &Path) -> Result<(String, Vec<u8>)> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("Can't read {}: {}", name_of(path), describe(&error)))?;
    match std::str::from_utf8(&bytes) {
        Ok(text) => Ok((text.to_owned(), bytes)),
        Err(_) => Err(format!(
            "{} isn't UTF-8 text. Runbook doesn't open it, so it can't damage it.",
            name_of(path)
        )),
    }
}

/// A read-only file stays as it is: the atomic write and the rename would otherwise replace it,
/// as they need only the folder to be writable.
fn assert_writable(path: &Path) -> Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|error| error.to_string())?;
    // SAFETY: the path is a valid C string for the whole call.
    if unsafe { libc::access(c_path.as_ptr(), libc::W_OK) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.kind() {
        ErrorKind::NotFound => Ok(()),
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            Err(format!("{} is read-only", name_of(path)))
        }
        _ => Err(describe(&error)),
    }
}

/// `Fix audio after update` → `fix-audio-after-update`. Letters and digits of any script are
/// kept, accents dropped (é → e); everything else becomes a single dash.
pub fn slugify(title: &str) -> String {
    let mut slug = String::new();
    // As a whole: a Σ at the end of a word has its own lower case.
    let plain: String = title.nfkd().filter(|c| !is_combining_mark(*c)).collect();
    for c in plain.to_lowercase().chars() {
        if is_letter_or_number(c) {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    match take_utf16(&slug, 80).trim_matches('-') {
        "" => "untitled".into(),
        slug => slug.into(),
    }
}

/// Renames `from` to `to` unless `to` exists; false if it does. A hard link fails on an
/// existing name, where a rename would replace it. On filesystems without hard links (FAT on
/// a USB stick), it falls back to checking first.
fn move_without_replacing(from: &Path, to: &Path) -> io::Result<bool> {
    match std::fs::hard_link(from, to) {
        Ok(()) => std::fs::remove_file(from).map(|()| true),
        Err(error) => match error.raw_os_error() {
            Some(libc::EEXIST) => Ok(false),
            Some(libc::EPERM | libc::ENOTSUP | libc::EXDEV) => {
                if to.symlink_metadata().is_ok() {
                    return Ok(false);
                }
                std::fs::rename(from, to).map(|()| true)
            }
            _ => Err(error),
        },
    }
}

fn to_title(value: &str) -> Result<String> {
    match value.trim() {
        "" => Err("A runbook needs a title".into()),
        title => Ok(title.into()),
    }
}
