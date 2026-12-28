//! The folders a user names for a repo's tasks (`git config igris.read`): a toolchain in their
//! home, a package cache. Read-only, for the agent and the check alike.

use std::io;
use std::path::{Path, PathBuf};

use igris_sandbox::paths::Root;
use igris_sandbox::srt;

use crate::Config;
use crate::claude::Host;

/// What a task's sandbox gets for its tools.
#[derive(Clone, Default)]
pub(crate) struct Tools {
    /// Read-only: to be denied writes too, since srt opens some folders in a home for writing
    /// when they can be read.
    pub(crate) read: Vec<PathBuf>,
    /// The user's own `PATH` entries inside a folder they named, in order.
    pub(crate) path: Vec<PathBuf>,
}

/// The folders in `named`, readable, and linked at the same place under the task's `home`:
/// tools look for `~/.cargo/registry` or `~/.rustup`, whichever home that is.
pub(crate) fn tools(
    named: &[PathBuf],
    repo: &Path,
    cfg: &Config,
    host: &Host,
    home: &Root,
) -> Result<Tools, String> {
    let mut own = Vec::new();
    for dir in [&cfg.paths.data, &cfg.paths.runtime, &repo.join(".igris")] {
        own.push(dir.canonicalize().map_err(|e| e.to_string())?);
    }
    let top = repo.canonicalize().map_err(|e| e.to_string())?;
    let user_home = host.home.canonicalize().unwrap_or_default();
    let mut read = Vec::new();
    for (i, folder) in named.iter().enumerate() {
        let at = |e: io::Error| format!("igris.read names {}: {e}", folder.display());
        if !folder.is_absolute() {
            return Err(format!(
                "igris.read names {folder:?}, which isn't a full path"
            ));
        }
        let real = folder.canonicalize().map_err(at)?;
        // The repo's files change with every task that lands, so none of its links names a folder.
        if led_by(&top, folder).map_err(at)? {
            return Err(format!(
                "igris.read names {}, which goes through a link in the repo; name the folder \
                 it leads to",
                folder.display()
            ));
        }
        if !real.is_dir() {
            return Err(format!(
                "igris.read names {}, which isn't a folder",
                folder.display()
            ));
        }
        if let Some(own) = own
            .iter()
            .find(|o| o.starts_with(&real) || real.starts_with(o))
        {
            return Err(format!(
                "igris.read names {}, which would show a task IGris's own folder {}",
                folder.display(),
                own.display()
            ));
        }
        read.push(real.clone());
        // Named twice, or inside another named folder: that one's link leads to it.
        let covered = |o: &PathBuf| o != folder && folder.starts_with(o);
        if named[..i].contains(folder) || named.iter().any(covered) {
            continue;
        }
        // However the home and the folder are spelled: a home can be behind a link.
        let rel = [
            (folder, &host.home),
            (folder, &user_home),
            (&real, &user_home),
        ]
        .into_iter()
        .filter(|(_, home)| !home.as_os_str().is_empty())
        .find_map(|(folder, home)| folder.strip_prefix(home).ok());
        if let Some(rel) = rel {
            if let Some(parent) = rel.parent() {
                home.create_private_dir_all(parent).map_err(at)?;
            }
            home.symlink(&real, rel).map_err(at)?;
        }
    }
    let user_path = srt::absolute_path(host.path.as_deref()).unwrap_or_default();
    let path = std::env::split_paths(&user_path)
        .filter_map(|d| d.canonicalize().ok())
        .filter(|d| read.iter().any(|r| d.starts_with(r)))
        // `PATH` can't hold a `:` in a name: it would name other folders.
        .filter(|d| std::env::join_paths([d]).is_ok())
        .collect();
    // Debian and Ubuntu name `cc` and others through links here, all to programs in /usr.
    let links = Path::new("/etc/alternatives");
    if cfg!(target_os = "linux") && links.is_dir() {
        read.push(links.to_owned());
    }
    Ok(Tools { read, path })
}

/// Whether a link inside `top` decides where `path` leads, directly or through other links.
/// Only for a path that exists, so its links don't go in circles.
fn led_by(top: &Path, path: &Path) -> io::Result<bool> {
    for p in path.ancestors() {
        let Some(dir) = p.parent().filter(|_| p.is_symlink()) else {
            continue;
        };
        let dir = dir.canonicalize()?;
        if dir.starts_with(top) || led_by(top, &dir.join(p.read_link()?))? {
            return Ok(true);
        }
    }
    Ok(false)
}
