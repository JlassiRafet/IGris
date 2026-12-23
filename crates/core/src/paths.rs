//! Where the core keeps its database, logs and socket.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// `sun_path` is 104 bytes on macOS and the BSDs (108 on Linux), including the final NUL.
pub const SOCKET_PATH_MAX: usize = 103;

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
