//! Where the core keeps its database, logs and socket.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// `sun_path` is 104 bytes on macOS and the BSDs (108 on Linux), including the final NUL.
pub const SOCKET_PATH_MAX: usize = 103;
/// Linux's `sun_path` limit without the final NUL; srt's sockets exist only on Linux here.
pub const LINUX_SOCKET_MAX: usize = 107;
/// The longest task id IGris makes: a 24-byte slug, `-`, 4 hex digits.
pub const LONGEST_TASK_ID: usize = 29;

#[derive(Clone, Debug)]
pub struct Paths {
    /// `$XDG_DATA_HOME/igris`: database, logs, built-in recordings.
    pub data: PathBuf,
    /// Private folder for the socket (and later the mailbox).
    pub runtime: PathBuf,
}

impl Paths {
    /// Linux: `$XDG_RUNTIME_DIR/igris`. Without a runtime dir (macOS has none), a short
    /// private folder: `/tmp/igris-<uid>`, which `ensure` checks is ours and 0700.
    pub fn from_env() -> io::Result<Paths> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let data = match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => home
                .ok_or_else(|| io::Error::other("HOME is not set"))?
                .join(".local/share"),
        }
        .join("igris");
        let runtime = match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            Some(r) => PathBuf::from(r).join("igris"),
            None => PathBuf::from(format!("/tmp/igris-{}", nix::unistd::getuid())),
        };
        Ok(Paths { data, runtime })
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime.join("core.sock")
    }

    /// srt puts its proxy sockets in each task's `mailbox/<task>/srt-tmp/`: whether the
    /// longest of them fits a Linux socket path for a task id of `task_len` bytes. `Err`
    /// holds that socket path's length.
    pub fn srt_sockets_fit(&self, task_len: usize) -> Result<(), usize> {
        // `<runtime>/mailbox/<task>/srt-tmp/claude-socks-<16 hex>.sock`, srt's longest.
        let len = self.runtime.as_os_str().len()
            + "/mailbox/".len()
            + task_len
            + "/srt-tmp/".len()
            + "claude-socks-0123456789abcdef.sock".len();
        if len > LINUX_SOCKET_MAX {
            Err(len)
        } else {
            Ok(())
        }
    }

    pub fn db(&self) -> PathBuf {
        self.data.join("igris.db")
    }

    /// The pinned srt `igris doctor` installs: run as `<data>/srt/node_modules/.bin/srt`.
    pub fn srt(&self) -> PathBuf {
        self.data.join("srt")
    }

    /// Creates both folders owner-only, and refuses a runtime folder someone else made.
    pub fn ensure(&self) -> io::Result<()> {
        for dir in [&self.data, &self.runtime] {
            if let Some(parent) = dir.parent() {
                fs::create_dir_all(parent)?;
            }
            match DirBuilder::new().mode(0o700).create(dir) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
        }
        private_dir(&self.runtime)?;
        let len = self.socket().as_os_str().len();
        if len > SOCKET_PATH_MAX {
            return Err(io::Error::other(format!(
                "socket path {} is {len} bytes; the limit is {SOCKET_PATH_MAX}",
                self.socket().display()
            )));
        }
        Ok(())
    }
}

/// A real folder (not a link), owned by us, that nobody else can enter.
fn private_dir(dir: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(dir)?;
    let ours = m.uid() == nix::unistd::getuid().as_raw();
    if !m.is_dir() || !ours {
        return Err(io::Error::other(format!(
            "{} is not a folder owned by you",
            dir.display()
        )));
    }
    if m.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime(r: &str) -> Paths {
        Paths {
            data: PathBuf::from("/d"),
            runtime: PathBuf::from(r),
        }
    }

    #[test]
    fn srt_sockets_fit_under_the_usual_runtime_folders_only() {
        for r in [
            "/run/user/1000/igris",
            "/run/user/1000000/igris",
            "/tmp/igris-1000",
        ] {
            assert_eq!(runtime(r).srt_sockets_fit(LONGEST_TASK_ID), Ok(()), "{r}");
        }
        let long = runtime("/home/someone/a-kit-folder/s3/run/igris");
        let len = long.srt_sockets_fit(LONGEST_TASK_ID).unwrap_err();
        assert!(len > LINUX_SOCKET_MAX, "{len}");
        // A short task id leaves more room than the longest.
        let edge = runtime("/run/user/1000/igris/xxxxxx");
        assert!(edge.srt_sockets_fit(LONGEST_TASK_ID).is_err());
        assert_eq!(edge.srt_sockets_fit(4), Ok(()));
    }
}
