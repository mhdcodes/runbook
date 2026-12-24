//! A child process on a pseudoterminal of its own.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use super::env::Env;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
}

impl PtySize {
    fn winsize(self) -> libc::winsize {
        libc::winsize {
            ws_row: self.rows,
            ws_col: self.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }
}

pub struct Pty {
    pub master: File,
    pub child: Child,
}

pub fn spawn(
    program: &str,
    args: &[&str],
    env: &Env,
    cwd: &Path,
    size: PtySize,
) -> io::Result<Pty> {
    // A missing folder would otherwise be reported as a missing program.
    if !cwd.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} isn't a folder", cwd.display()),
        ));
    }
    let (master, slave) = open(size)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(env)
        .current_dir(cwd)
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: only async-signal-safe calls run between fork and exec.
    unsafe {
        command.pre_exec(|| {
            // A session of its own, with the pty (stdin) as its controlling terminal.
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            // Signals the app ignores or blocks would stay so in every command.
            for signal in 1..32 {
                libc::signal(signal, libc::SIG_DFL);
            }
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            Ok(())
        });
    }
    let child = command.spawn()?;
    Ok(Pty {
        master: File::from(master),
        child,
    })
}

fn open(size: PtySize) -> io::Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty fills in the two descriptors, which nothing else owns yet.
    unsafe {
        let result = libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &size.winsize(),
        );
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        let (master, slave) = (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave));
        for fd in [&master, &slave] {
            // Not inherited by other children: an open copy would keep the pty alive.
            if libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        // UTF-8 input, so erasing a character in a cooked line removes all its bytes.
        let mut mode: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(slave.as_raw_fd(), &mut mode) == 0 {
            mode.c_iflag |= libc::IUTF8;
            libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &mode);
        }
        Ok((master, slave))
    }
}

/// The process group Ctrl+C reaches.
pub fn foreground_group(master: &File) -> i32 {
    // SAFETY: the descriptor is open.
    unsafe { libc::tcgetpgrp(master.as_raw_fd()) }
}

pub fn resize(master: &File, size: PtySize) {
    // SAFETY: the descriptor is open, and TIOCSWINSZ only reads the struct. It fails if the
    // pty closed in the meantime, which the exit reports.
    unsafe {
        libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size.winsize());
    }
}
