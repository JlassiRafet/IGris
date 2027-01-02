//! Agent adapters. Each turns one agent's own protocol into `AgentEvent`s and takes
//! `AgentCommand`s; the rest of IGris doesn't care which agent runs.

use std::io;
use std::path::Path;

use igris_sandbox::paths::Root;

pub mod claude;
pub mod codex;
pub mod fake;

/// An agent's config folder `name` in the task's `home`, with nothing in it but what a reply
/// `keep`s. A link or file the agent left in the folder's place is removed, never followed.
pub fn fresh_config(home: &Root, name: &str, keep: &str) -> io::Result<Root> {
    let name = Path::new(name);
    match std::fs::symlink_metadata(home.path().join(name)) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => home.remove_file(name)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    home.create_private_dir_all(name)?;
    let config = home.open_dir(name)?;
    for entry in config.entries(Path::new(""))? {
        if entry != keep {
            config.remove_dir_all(Path::new(&entry))?;
        }
    }
    Ok(config)
}

/// Whether the agent saved the conversation `id` in its `sessions` folder: each has a file with
/// its id in the name, at most three folders down. Links aren't followed.
pub fn saved_conversation(sessions: &Path, id: &str) -> bool {
    fn within(dir: &Path, id: &str, depth: u8) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        entries.flatten().any(|e| match e.file_type() {
            Ok(t) if t.is_file() => e.file_name().to_string_lossy().contains(id),
            Ok(t) => t.is_dir() && depth > 0 && within(&e.path(), id, depth - 1),
            Err(_) => false,
        })
    }
    within(sessions, id, 3)
}

/// A file that starts with `#!`.
fn is_script(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| &head == b"#!")
}

/// `name` at `version` can run: `tested` or newer. Otherwise why, as a sentence without its
/// full stop.
fn tested_or_newer(name: &str, version: &str, tested: &str) -> Result<(), String> {
    let triple = |v: &str| -> Option<(u32, u32, u32)> {
        let mut p = v.split('.').map(|n| n.parse::<u32>().ok());
        let t = (p.next()??, p.next()??, p.next()??);
        p.next().is_none().then_some(t)
    };
    match (triple(version), triple(tested)) {
        (Some(have), Some(want)) if have >= want => Ok(()),
        (Some(_), _) => Err(format!(
            "{name} {version} is older than the tested {tested}; update {name}"
        )),
        (None, _) => Err(format!(
            "{name} reported its version as {version:?}, which IGris can't read"
        )),
    }
}
