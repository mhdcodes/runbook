//! One Runbook at a time for a config folder: a second launch brings the first one's window
//! forward and ends.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

pub enum Instance {
    /// Held for as long as the app runs.
    First(Lock),
    /// Another one is running, and has been told.
    Second,
}

pub struct Lock {
    _file: File,
    listener: UnixListener,
}

/// What a later launch says, followed by its activation token.
const ACTIVATE: &str = "activate ";
/// Tokens are far shorter.
const LONGEST: u64 = 4096;

/// `token` lets the first one bring its window forward, where the desktop wants one for that.
pub fn claim(config_dir: &Path, token: &str) -> io::Result<Instance> {
    fs::create_dir_all(config_dir)?;
    let file = File::create(config_dir.join("instance.lock"))?;
    let socket = config_dir.join("instance.sock");
    // SAFETY: the descriptor is open for as long as `file` is.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::WouldBlock {
            return Err(error);
        }
        // The first one may have no window yet: it is still starting then, and will show one.
        if let Ok(mut stream) = UnixStream::connect(&socket) {
            let _ = stream.write_all(format!("{ACTIVATE}{token}").as_bytes());
        }
        return Ok(Instance::Second);
    }
    // With the lock held, a socket there is one that a crash left.
    let _ = fs::remove_file(&socket);
    Ok(Instance::First(Lock {
        _file: file,
        listener: UnixListener::bind(&socket)?,
    }))
}

impl Lock {
    /// Calls back with its token, on a thread of its own, for each later launch.
    pub fn on_launch(&self, notify: impl Fn(String) + Send + 'static) -> io::Result<()> {
        let listener = self.listener.try_clone()?;
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut said = String::new();
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                let _ = stream.take(LONGEST).read_to_string(&mut said);
                if let Some(token) = said.strip_prefix(ACTIVATE) {
                    notify(token.to_owned());
                }
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_launch_tells_the_first() {
        let dir = crate::testing::TempDir::new();
        let Ok(Instance::First(lock)) = claim(&dir, "token") else {
            panic!("the first gets the lock")
        };
        let (sender, launches) = std::sync::mpsc::channel();
        lock.on_launch(move |_| _ = sender.send(())).unwrap();
        assert!(matches!(claim(&dir, "token"), Ok(Instance::Second)));
        launches.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn a_crash_leaves_nothing_in_the_way() {
        let dir = crate::testing::TempDir::new();
        drop(claim(&dir, "token").unwrap());
        assert!(dir.join("instance.sock").exists());
        assert!(matches!(claim(&dir, "token"), Ok(Instance::First(_))));
    }
}
