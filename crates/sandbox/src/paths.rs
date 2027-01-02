//! Every write or delete IGris makes goes through a [`Root`]: a path is opened relative to a
//! descriptor of the root, and anything that would resolve outside it is refused.
//!
//! - `..`, and absolute paths that don't start with the root's path, are refused up front.
//! - Linux: `openat2` with `RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS`, so a symlink inside the
//!   root may be followed but never out of it. If the kernel lacks `openat2` (`ENOSYS`), the
//!   descriptor walk below is used instead.
//! - macOS: a descriptor walk opening each component with `O_NOFOLLOW`, so no symlink is ever
//!   followed.
//! - Creating directories and removing trees always use the walk: they never follow a symlink.

use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Component, Path, PathBuf};

use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::AtFlags;
use nix::fcntl::{OFlag, openat};
use nix::sys::stat::{FchmodatFlags, Mode, SFlag, fchmod, fchmodat, fstat, fstatat, mkdirat};
use nix::unistd::{UnlinkatFlags, unlinkat};

pub struct Root {
    fd: OwnedFd,
    path: PathBuf,
    openat2: bool,
}

impl Root {
    /// Opens `path` as a root. The root itself is trusted: IGris picks it.
    pub fn open(path: &Path) -> io::Result<Root> {
        let fd = nix::fcntl::open(path, dir_flags(), Mode::empty())?;
        Ok(Root {
            fd,
            path: path.to_owned(),
            openat2: cfg!(target_os = "linux"),
        })
    }

    /// Like [`Root::open`], but always uses the descriptor walk (what macOS does), so Linux
    /// tests cover that path too.
    #[doc(hidden)]
    pub fn open_walk_only(path: &Path) -> io::Result<Root> {
        Ok(Root {
            openat2: false,
            ..Root::open(path)?
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read(&self, rel: &Path) -> io::Result<File> {
        Ok(self
            .open_beneath(rel, OFlag::O_RDONLY, Mode::empty())?
            .into())
    }

    /// Opens for writing, creating (mode 0666 minus umask) or truncating.
    pub fn write(&self, rel: &Path) -> io::Result<File> {
        let flags = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_TRUNC;
        Ok(self
            .open_beneath(rel, flags, Mode::from_bits_truncate(0o666))?
            .into())
    }

    /// A directory beneath this root, as a root of its own.
    pub fn open_dir(&self, rel: &Path) -> io::Result<Root> {
        let fd = self.open_beneath(rel, dir_flags(), Mode::empty())?;
        let path = self.path.join(self.relative(rel)?);
        Ok(Root {
            fd,
            path,
            openat2: self.openat2,
        })
    }

    pub fn create_dir_all(&self, rel: &Path) -> io::Result<()> {
        self.mkdirs(rel, false)
    }

    /// Like [`Root::create_dir_all`], but every folder on the way ends up owner-only (0700).
    pub fn create_private_dir_all(&self, rel: &Path) -> io::Result<()> {
        self.mkdirs(rel, true)
    }

    fn mkdirs(&self, rel: &Path, private: bool) -> io::Result<()> {
        let mode = if private {
            Mode::S_IRWXU
        } else {
            Mode::from_bits_truncate(0o777)
        };
        let mut cur = dup(self.fd.as_fd())?;
        for name in components(self.relative(rel)?) {
            match mkdirat(&cur, name, mode) {
                Ok(()) | Err(Errno::EEXIST) => {}
                Err(e) => return Err(e.into()),
            }
            let open = || openat(&cur, name, dir_flags() | OFlag::O_NOFOLLOW, Mode::empty());
            let next = match open() {
                Err(Errno::EACCES) if private => {
                    unlock(cur.as_fd(), name)?;
                    open()?
                }
                other => other?,
            };
            cur = next;
            if private && fstat(&cur)?.st_mode & 0o777 != 0o700 {
                fchmod(&cur, Mode::S_IRWXU)?;
            }
        }
        Ok(())
    }

    /// Removes a file or a symlink (never its target).
    pub fn remove_file(&self, rel: &Path) -> io::Result<()> {
        let (parent, name) = self.parent_and_name(rel)?;
        Ok(unlinkat(&parent, name, UnlinkatFlags::NoRemoveDir)?)
    }

    /// Removes a directory and everything in it. Symlinks inside are removed, never followed.
    pub fn remove_dir_all(&self, rel: &Path) -> io::Result<()> {
        let (parent, name) = self.parent_and_name(rel)?;
        remove_tree(parent.as_fd(), name)
    }

    /// The names in a directory beneath this root (no `.` or `..`).
    pub fn entries(&self, rel: &Path) -> io::Result<Vec<std::ffi::OsString>> {
        use std::os::unix::ffi::OsStrExt;
        let mut dir = Dir::from_fd(self.open_beneath(rel, dir_flags(), Mode::empty())?)?;
        let names = dir
            .iter()
            .map(|e| e.map(|e| OsStr::from_bytes(e.file_name().to_bytes()).to_owned()))
            .filter(|n| !matches!(n.as_ref().map(|n| n.as_bytes()), Ok(b".") | Ok(b"..")))
            .collect::<Result<_, _>>()?;
        Ok(names)
    }

    /// Makes `rel` a symlink to `target`. The link is made beneath the root; its target is
    /// written as given and never followed here.
    pub fn symlink(&self, target: &Path, rel: &Path) -> io::Result<()> {
        let (parent, name) = self.parent_and_name(rel)?;
        Ok(nix::unistd::symlinkat(target, &parent, name)?)
    }

    fn parent_and_name<'a>(&self, rel: &'a Path) -> io::Result<(OwnedFd, &'a OsStr)> {
        let rel = self.relative(rel)?;
        let name = rel.file_name().ok_or_else(|| refused("the root itself"))?;
        let parent = rel.parent().unwrap_or(Path::new(""));
        Ok((self.open_beneath(parent, dir_flags(), Mode::empty())?, name))
    }

    fn open_beneath(&self, rel: &Path, flags: OFlag, mode: Mode) -> io::Result<OwnedFd> {
        let rel = self.relative(rel)?;
        let rel = if rel.as_os_str().is_empty() {
            Path::new(".")
        } else {
            rel
        };
        #[cfg(target_os = "linux")]
        if self.openat2 {
            use nix::fcntl::{OpenHow, ResolveFlag, openat2};
            let how = OpenHow::new()
                .flags(flags | OFlag::O_CLOEXEC)
                .mode(if flags.contains(OFlag::O_CREAT) {
                    mode
                } else {
                    Mode::empty()
                })
                .resolve(ResolveFlag::RESOLVE_BENEATH | ResolveFlag::RESOLVE_NO_MAGICLINKS);
            match openat2(&self.fd, rel, how) {
                Err(Errno::ENOSYS) => {} // no openat2 here (old kernel, seccomp): walk instead
                r => return Ok(r?),
            }
        }
        walk(self.fd.as_fd(), rel, flags, mode)
    }

    /// `rel` made relative to the root, or refused. Lexical only: the open does the rest.
    fn relative<'a>(&self, rel: &'a Path) -> io::Result<&'a Path> {
        let rel = if rel.is_absolute() {
            rel.strip_prefix(&self.path)
                .map_err(|_| refused("an absolute path outside the root"))?
        } else {
            rel
        };
        if rel
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err(refused("a path with `..`"));
        }
        Ok(rel)
    }
}

/// Opens each directory component with `O_NOFOLLOW`, then the last one with `flags`.
fn walk(root: BorrowedFd, rel: &Path, flags: OFlag, mode: Mode) -> io::Result<OwnedFd> {
    let names: Vec<&OsStr> = components(rel).collect();
    let Some((last, dirs)) = names.split_last() else {
        return Ok(openat(root, ".", flags | OFlag::O_CLOEXEC, mode)?);
    };
    let mut cur = dup(root)?;
    for name in dirs {
        cur = openat(&cur, *name, dir_flags() | OFlag::O_NOFOLLOW, Mode::empty())?;
    }
    Ok(openat(
        &cur,
        *last,
        flags | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        mode,
    )?)
}

/// Lets the owner back into a folder whose mode keeps even them out (an agent's `chmod 0` in
/// its own home). Only a real folder, checked without following links, is changed.
fn unlock(parent: BorrowedFd, name: &OsStr) -> io::Result<()> {
    let st = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    if SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT != SFlag::S_IFDIR {
        return Err(Errno::EACCES.into());
    }
    fchmodat(parent, name, Mode::S_IRWXU, FchmodatFlags::FollowSymlink)?;
    Ok(())
}

fn remove_tree(parent: BorrowedFd, name: &OsStr) -> io::Result<()> {
    let open = || openat(parent, name, dir_flags() | OFlag::O_NOFOLLOW, Mode::empty());
    let opened = match open() {
        Err(Errno::EACCES) => {
            unlock(parent, name)?;
            open()
        }
        other => other,
    };
    match opened {
        Ok(fd) => {
            // We must be able to list it and to remove what's in it.
            let mode = fstat(&fd)?.st_mode;
            if mode & 0o700 != 0o700 {
                fchmod(&fd, Mode::from_bits_truncate((mode | 0o700) & 0o7777))?;
            }
            let mut dir = Dir::from_fd(fd)?;
            // Collect first: changing a directory while reading it can skip entries.
            let children: Vec<CString> = dir
                .iter()
                .map(|e| e.map(|e| e.file_name().to_owned()))
                .filter(|n| !matches!(n.as_ref().map(|n| n.to_bytes()), Ok(b".") | Ok(b"..")))
                .collect::<Result<_, _>>()?;
            for child in children {
                use std::os::unix::ffi::OsStrExt;
                remove_tree(dir.as_fd(), OsStr::from_bytes(child.to_bytes()))?;
            }
            Ok(unlinkat(parent, name, UnlinkatFlags::RemoveDir)?)
        }
        // A file or a symlink: remove the entry itself.
        Err(Errno::ENOTDIR | Errno::ELOOP) => {
            Ok(unlinkat(parent, name, UnlinkatFlags::NoRemoveDir)?)
        }
        Err(e) => Err(e.into()),
    }
}

fn components(rel: &Path) -> impl Iterator<Item = &OsStr> {
    rel.components().filter_map(|c| match c {
        Component::Normal(n) => Some(n),
        _ => None,
    })
}

fn dir_flags() -> OFlag {
    OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC
}

fn dup(fd: BorrowedFd) -> io::Result<OwnedFd> {
    fd.try_clone_to_owned()
}

fn refused(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, format!("refused {what}"))
}
