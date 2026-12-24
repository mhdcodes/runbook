//! AppImage updates, on the user's say: one check at launch, then the download and the install
//! wait for the banner's buttons. The .deb and dev runs never get here.
//!
//! The download goes next to the AppImage (so a folder we can't write to fails in the banner,
//! not silently at quit), and quitting renames it over the old one.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use sha2::{Digest, Sha512};

use crate::shell::env::{build_shell_env, process_env};
use crate::types::UpdateState;

/// This build's version: a release sets it from its tag.
pub const VERSION: &str = match option_env!("RUNBOOK_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Where the releases are; the file has the format electron-builder uses, which earlier versions of the app read too.
const RELEASES: &str = "https://github.com/mhdcodes/runbook/releases/latest/download";
const RELEASE_FILE: &str = "latest-linux.yml";

/// Where releases come from: GitHub, or a fake in tests. Both calls block.
pub trait UpdateSource: Send + Sync {
    /// The newer release's version, or `None` when this one is the latest.
    fn check(&self) -> io::Result<Option<String>>;
    /// Writes the newer release's whole AppImage to `to`, reporting percentages.
    fn download(&self, to: &mut File, progress: &mut dyn FnMut(f64)) -> io::Result<()>;
}

/// The AppImage running, if this is one. APPIMAGE is set by the AppImage's runtime, and also
/// for everything started from another AppImage (a terminal, say), so this executable must be
/// inside the mount too.
pub fn running_app_image() -> Option<PathBuf> {
    let var = |name| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let mount = var("APPDIR")?;
    std::env::current_exe()
        .ok()?
        .starts_with(mount)
        .then(|| var("APPIMAGE"))?
}

type Listener = Box<dyn Fn(UpdateState) + Send + Sync>;

/// `check` and `download` block, so they belong on a thread of their own.
pub struct Updater {
    source: Box<dyn UpdateSource>,
    app_image: PathBuf,
    /// The new AppImage, beside the old one until the app quits.
    staged: PathBuf,
    state: Mutex<UpdateState>,
    listener: Listener,
}

impl Updater {
    pub fn new(source: Box<dyn UpdateSource>, app_image: PathBuf, listener: Listener) -> Arc<Self> {
        let name = app_image
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let staged = app_image.with_file_name(format!(".{name}.update"));
        Arc::new(Self {
            source,
            app_image,
            staged,
            state: Mutex::new(UpdateState::Idle),
            listener,
        })
    }

    pub fn app_image(&self) -> &Path {
        &self.app_image
    }

    pub fn state(&self) -> UpdateState {
        self.state
            .lock()
            .expect("no panic while holding it")
            .clone()
    }

    fn set(&self, state: UpdateState) {
        *self.state.lock().expect("no panic while holding it") = state.clone();
        (self.listener)(state);
    }

    /// Looks for a newer release. Offline or failing, it stays idle: nothing to show.
    pub fn check(&self) {
        if self.state() != UpdateState::Idle {
            return;
        }
        // Left over from a launch that downloaded an update but didn't quit cleanly.
        let _ = fs::remove_file(&self.staged);
        match self.source.check() {
            Ok(Some(version)) => self.set(UpdateState::Available { version }),
            Ok(None) => {}
            Err(error) => eprintln!("Could not check for updates: {error}"),
        }
    }

    /// Downloads the update beside the AppImage; also the banner's Try again.
    pub fn download(&self) {
        let version = {
            let mut state = self.state.lock().expect("no panic while holding it");
            let (UpdateState::Available { version } | UpdateState::Failed { version, .. }) =
                state.clone()
            else {
                return;
            };
            *state = UpdateState::Downloading {
                version: version.clone(),
                percent: 0,
            };
            version
        };
        (self.listener)(self.state());
        let mut last = 0;
        let staged = self.stage(&mut |percent| {
            let percent = percent.clamp(0.0, 100.0) as u8;
            if percent != last {
                last = percent;
                self.set(UpdateState::Downloading {
                    version: version.clone(),
                    percent,
                });
            }
        });
        match staged {
            Ok(()) => self.set(UpdateState::Ready { version }),
            Err(error) => {
                eprintln!("Could not download the update: {error}");
                let _ = fs::remove_file(&self.staged);
                self.set(UpdateState::Failed {
                    version,
                    message: self.message_of(&error),
                });
            }
        }
    }

    fn stage(&self, progress: &mut dyn FnMut(f64)) -> io::Result<()> {
        // Removed first and then created exclusively, so whatever was at that name, a symlink
        // included, is never written through.
        match fs::remove_file(&self.staged) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&self.staged)?;
        self.source.download(&mut file, progress)?;
        file.set_permissions(fs::Permissions::from_mode(0o755))?;
        file.sync_all()
    }

    /// Replaces the AppImage with the downloaded one, as the app quits. The running app keeps
    /// the old file open, so it's unaffected. Returns whether it was replaced.
    pub fn install(&self) -> bool {
        if !matches!(self.state(), UpdateState::Ready { .. }) {
            return false;
        }
        fs::rename(&self.staged, &self.app_image)
            .inspect_err(|error| eprintln!("Could not install the update: {error}"))
            .is_ok()
    }

    fn message_of(&self, error: &io::Error) -> String {
        match error.kind() {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => format!(
                "Runbook can't write to {}, where its AppImage is",
                self.app_image.parent().unwrap_or(Path::new("/")).display()
            ),
            ErrorKind::StorageFull => "There isn't enough disk space for it".into(),
            _ => error.to_string(),
        }
    }
}

/// Starts the AppImage again once this process has exited, for Restart now. It waits in a
/// plain sh, outside the mount that goes away as the app exits, so the new instance also finds
/// the single-instance lock free.
pub fn start_after_exit(app_image: &Path) {
    let script = r#"while kill -0 "$1" 2>/dev/null; do sleep 0.1; done; exec "$2""#;
    // The environment without the old mount's paths, as for the user's shells.
    let process = process_env();
    let mut env = build_shell_env(&process);
    match process.get("TERM") {
        Some(term) => env.insert("TERM".into(), term.clone()),
        None => env.remove("TERM"),
    };
    let started = Command::new("/bin/sh")
        .args(["-c", script, "sh", &std::process::id().to_string()])
        .arg(app_image)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    if let Err(error) = started {
        eprintln!("Could not start Runbook again: {error}");
    }
}

/// The latest GitHub release.
pub struct GithubSource {
    agent: ureq::Agent,
    /// Where the latest release's files are.
    releases: String,
    current: semver::Version,
    release: Mutex<Option<Release>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Release {
    version: String,
    file: String,
    sha512: String,
}

impl Release {
    /// Reads the few top-level entries needed from the release's description.
    fn parse(text: &str) -> Option<Self> {
        let entry = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
                .map(|value| value.trim().trim_matches(['\'', '"']).to_owned())
                .filter(|value| !value.is_empty())
        };
        // A plain file name: it becomes part of a URL.
        let file = entry("path").filter(|name| !name.contains('/'))?;
        Some(Self {
            version: entry("version")?,
            file,
            sha512: entry("sha512")?,
        })
    }

    fn is_newer_than(&self, current: &semver::Version) -> bool {
        semver::Version::parse(&self.version)
            .is_ok_and(|version| version.pre.is_empty() && version > *current)
    }
}

impl Default for GithubSource {
    fn default() -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .user_agent("Runbook")
            .build();
        Self {
            agent: config.into(),
            releases: RELEASES.into(),
            current: semver::Version::parse(VERSION).expect("a valid version"),
            release: Mutex::new(None),
        }
    }
}

impl UpdateSource for GithubSource {
    fn check(&self) -> io::Result<Option<String>> {
        let text = self
            .agent
            .get(format!("{}/{RELEASE_FILE}", self.releases))
            .call()
            .and_then(|mut response| response.body_mut().read_to_string())
            .map_err(io::Error::other)?;
        let release = Release::parse(&text)
            .ok_or_else(|| io::Error::other("The release has no description of its files"))?;
        let newer = release.is_newer_than(&self.current).then_some(release);
        let version = newer.as_ref().map(|release| release.version.clone());
        *self.release.lock().expect("no panic while holding it") = newer;
        Ok(version)
    }

    fn download(&self, to: &mut File, progress: &mut dyn FnMut(f64)) -> io::Result<()> {
        let release = self
            .release
            .lock()
            .expect("no panic while holding it")
            .clone();
        let release = release.ok_or_else(|| io::Error::other("There is no newer release"))?;
        let url = format!("{}/{}", self.releases, release.file);
        let body = self
            .agent
            .get(url)
            .call()
            .map_err(io::Error::other)?
            .into_body();
        let length = body.content_length();
        copy_verified(body.into_reader(), length, &release.sha512, to, progress)
    }
}

/// Copies a download, failing unless it is the one the checksum is of.
fn copy_verified(
    mut from: impl Read,
    length: Option<u64>,
    sha512: &str,
    to: &mut File,
    progress: &mut dyn FnMut(f64),
) -> io::Result<()> {
    let mut hash = Sha512::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut copied = 0u64;
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        hash.update(&buffer[..read]);
        to.write_all(&buffer[..read])?;
        copied += read as u64;
        if let Some(length) = length.filter(|length| *length > 0) {
            progress(copied as f64 / length as f64 * 100.0);
        }
    }
    if base64::engine::general_purpose::STANDARD.encode(hash.finalize()) != sha512 {
        return Err(io::Error::other("sha512 checksum mismatch"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        version: io::Result<Option<&'static str>>,
        progress: Vec<f64>,
        /// Downloads that fail before one works.
        failures: AtomicUsize,
    }
    impl UpdateSource for Fake {
        fn check(&self) -> io::Result<Option<String>> {
            match &self.version {
                Ok(version) => Ok(version.map(str::to_owned)),
                Err(_) => Err(io::Error::other("offline")),
            }
        }
        fn download(&self, to: &mut File, progress: &mut dyn FnMut(f64)) -> io::Result<()> {
            if self.failures.load(Ordering::SeqCst) > 0 {
                self.failures.fetch_sub(1, Ordering::SeqCst);
                return Err(io::Error::other("sha512 checksum mismatch"));
            }
            self.progress.iter().for_each(|percent| progress(*percent));
            to.write_all(b"new")
        }
    }

    struct Setup {
        root: TempDir,
        updater: Arc<Updater>,
        states: Arc<Mutex<Vec<UpdateState>>>,
    }
    fn setup(version: io::Result<Option<&'static str>>, failures: usize) -> Setup {
        let root = TempDir::new();
        fs::create_dir(root.join("apps")).unwrap();
        fs::write(root.join("apps/rb.AppImage"), "old").unwrap();
        let states: Arc<Mutex<Vec<UpdateState>>> = Arc::default();
        let seen = states.clone();
        let source = Fake {
            version,
            progress: vec![0.4, 12.6, 12.9, 100.0],
            failures: failures.into(),
        };
        let updater = Updater::new(
            Box::new(source),
            root.join("apps/rb.AppImage"),
            Box::new(move |state| seen.lock().unwrap().push(state)),
        );
        Setup {
            root,
            updater,
            states,
        }
    }
    impl Setup {
        fn staged(&self) -> PathBuf {
            self.root.join("apps/.rb.AppImage.update")
        }
        fn app(&self) -> String {
            fs::read_to_string(self.root.join("apps/rb.AppImage")).unwrap()
        }
    }

    #[test]
    fn offers_a_newer_version_and_downloads_nothing_until_asked() {
        let s = setup(Ok(Some("0.2.0")), 0);
        fs::write(s.staged(), "stale").unwrap();
        s.updater.check();
        assert_eq!(
            s.updater.state(),
            UpdateState::Available {
                version: "0.2.0".into()
            }
        );
        assert!(!s.staged().exists());
        assert!(!s.updater.install());
        assert_eq!(s.app(), "old");
    }

    #[test]
    fn stays_idle_with_nothing_newer_or_offline() {
        for version in [Ok(None), Err(io::Error::other(""))] {
            let s = setup(version, 0);
            s.updater.check();
            s.updater.download();
            assert_eq!(s.updater.state(), UpdateState::Idle);
        }
    }

    #[test]
    fn reports_whole_percentages_then_installs_on_quit() {
        let s = setup(Ok(Some("2")), 0);
        s.updater.check();
        s.updater.download();
        let version = || "2".to_owned();
        assert_eq!(
            s.states.lock().unwrap()[1..],
            [
                UpdateState::Downloading {
                    version: version(),
                    percent: 0
                },
                UpdateState::Downloading {
                    version: version(),
                    percent: 12
                },
                UpdateState::Downloading {
                    version: version(),
                    percent: 100
                },
                UpdateState::Ready { version: version() },
            ]
        );
        assert_eq!(
            fs::metadata(s.staged()).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(s.app(), "old");
        assert!(s.updater.install());
        assert_eq!(s.app(), "new");
        assert!(!s.staged().exists());
    }

    #[test]
    fn a_failed_download_can_be_tried_again() {
        let s = setup(Ok(Some("2")), 1);
        s.updater.check();
        s.updater.download();
        let message = "sha512 checksum mismatch".to_owned();
        assert_eq!(
            s.updater.state(),
            UpdateState::Failed {
                version: "2".into(),
                message
            }
        );
        assert!(!s.staged().exists());
        s.updater.download();
        assert_eq!(
            s.updater.state(),
            UpdateState::Ready {
                version: "2".into()
            }
        );
    }

    #[test]
    fn says_when_the_folder_is_not_writable() {
        let s = setup(Ok(Some("2")), 0);
        let apps = s.root.join("apps");
        s.updater.check();
        fs::set_permissions(&apps, fs::Permissions::from_mode(0o555)).unwrap();
        s.updater.download();
        fs::set_permissions(&apps, fs::Permissions::from_mode(0o755)).unwrap();
        let message = format!(
            "Runbook can't write to {}, where its AppImage is",
            apps.display()
        );
        assert_eq!(
            s.updater.state(),
            UpdateState::Failed {
                version: "2".into(),
                message
            }
        );
    }

    #[test]
    fn never_writes_through_a_link_at_the_staged_name() {
        let s = setup(Ok(Some("2")), 0);
        let target = s.root.join("elsewhere");
        fs::write(&target, "keep").unwrap();
        s.updater.check();
        symlink(&target, s.staged()).unwrap();
        s.updater.download();
        assert_eq!(fs::read_to_string(target).unwrap(), "keep");
        assert_eq!(fs::read_to_string(s.staged()).unwrap(), "new");
    }

    #[test]
    fn reads_a_release_and_compares_versions() {
        let text = "version: 0.2.0\nfiles:\n  - url: runbook-x86_64.AppImage\n    sha512: other\n    size: 9\npath: runbook-x86_64.AppImage\nsha512: abc==\nreleaseDate: '2026-10-30T00:00:00.000Z'\n";
        let release = Release::parse(text).unwrap();
        assert_eq!(
            (release.file.as_str(), release.sha512.as_str()),
            ("runbook-x86_64.AppImage", "abc==")
        );
        let newer =
            |current: &str| release.is_newer_than(&semver::Version::parse(current).unwrap());
        assert_eq!(
            [newer("0.1.9"), newer("0.2.0"), newer("0.10.0")],
            [true, false, false]
        );
        assert_eq!(
            Release::parse("version: 1.0.0\npath: ../x\nsha512: a"),
            None
        );
        assert_eq!(Release::parse("<html>"), None);
    }

    #[test]
    fn checks_the_download() {
        let root = TempDir::new();
        let hash = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(b"data"));
        let copy = |sha512: &str| {
            let mut file = File::create(root.join("x")).unwrap();
            copy_verified(&b"data"[..], Some(4), sha512, &mut file, &mut |_| {})
        };
        assert!(copy(&hash).is_ok());
        assert_eq!(
            copy("wrong").unwrap_err().to_string(),
            "sha512 checksum mismatch"
        );
    }

    /// Serves a release the way GitHub does, sending each file's address on to another.
    fn serve(description: String, file: Vec<u8>, length: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request = lines.next().unwrap().unwrap();
                while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
                let path = request.split(' ').nth(1).unwrap();
                let (head, body) = match path.strip_prefix("/files/") {
                    None => (
                        format!("302 Found\r\nLocation: /files{path}\r\nContent-Length: 0"),
                        Vec::new(),
                    ),
                    Some(RELEASE_FILE) => (
                        format!("200 OK\r\nContent-Length: {}", description.len()),
                        description.clone().into_bytes(),
                    ),
                    Some("new.AppImage") => {
                        (format!("200 OK\r\nContent-Length: {length}"), file.clone())
                    }
                    Some(_) => ("404 Not Found\r\nContent-Length: 0".into(), Vec::new()),
                };
                let head = format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n");
                stream.write_all(head.as_bytes()).unwrap();
                // The other side may have seen enough.
                let _ = stream.write_all(&body);
            }
        });
        address
    }

    #[test]
    fn restarts_once_this_process_is_gone() {
        const TEST: &str = "updater::tests::restarts_once_this_process_is_gone";
        // This test again, as the application that quits.
        if let Some(app_image) = std::env::var_os("RUNBOOK_TEST_RESTART") {
            start_after_exit(Path::new(&app_image));
            std::thread::sleep(Duration::from_millis(400));
            fs::write(Path::new(&app_image).with_file_name("gone"), "").unwrap();
            return;
        }
        let dir = TempDir::new();
        let app_image = dir.join("Runbook.AppImage");
        let script = r#"#!/bin/sh
cd "$(dirname "$0")"; [ -e gone ] && echo "after [$APPIMAGE][$APPDIR]" > next; mv next started
"#;
        fs::write(&app_image, script).unwrap();
        fs::set_permissions(&app_image, fs::Permissions::from_mode(0o755)).unwrap();
        let quits = Command::new(std::env::current_exe().unwrap())
            .args([TEST, "--exact"])
            .env("RUNBOOK_TEST_RESTART", &app_image)
            .env("APPIMAGE", &app_image)
            .env("APPDIR", "/tmp/.mount_old")
            .output()
            .unwrap();
        assert!(quits.status.success());
        let started = dir.join("started");
        for _ in 0..100 {
            if started.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(fs::read_to_string(started).unwrap(), "after [][]\n");
    }

    #[test]
    fn updates_from_a_server() {
        let new: Vec<u8> = (0..16_000_000u32).map(|at| (at % 251) as u8).collect();
        let sum = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&new));
        let release = format!("version: 99.0.0\npath: new.AppImage\nsha512: {sum}\n");
        let mut tampered = new.clone();
        tampered[9_000_000] ^= 1;
        let cut = new[..9_000_000].to_vec();

        for (file, arrives) in [(new.clone(), true), (tampered, false), (cut, false)] {
            let dir = TempDir::new();
            let app_image = dir.join("Runbook.AppImage");
            fs::write(&app_image, "old").unwrap();
            let source = GithubSource {
                releases: serve(release.clone(), file, new.len()),
                ..Default::default()
            };
            let updater = Updater::new(Box::new(source), app_image.clone(), Box::new(|_| {}));
            updater.check();
            let version = "99.0.0".to_owned();
            assert_eq!(updater.state(), UpdateState::Available { version });

            updater.download();
            assert_eq!(fs::read(&app_image).unwrap(), b"old");
            assert_eq!(updater.install(), arrives);
            let expected = if arrives { &new[..] } else { b"old" };
            assert!(fs::read(&app_image).unwrap() == expected);
            assert_eq!(
                fs::read_dir(app_image.parent().unwrap()).unwrap().count(),
                1
            );
            if arrives {
                let mode = fs::metadata(&app_image).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o755);
            } else {
                assert!(matches!(updater.state(), UpdateState::Failed { .. }));
            }
        }
    }
}
