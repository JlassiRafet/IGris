//! Every git call IGris makes: task worktrees under `.igris/worktrees/<task>` on branch
//! `igris/<task>`, commits and merges with the repo's hooks off, and removal through
//! `igris_sandbox::paths::Root`.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use igris_contracts::{BaseChoice, Worktree};
use igris_sandbox::paths::Root;

const WORKTREES: &str = ".igris/worktrees";
const EXCLUDE_LINE: &str = ".igris/";

/// Serializes changes to git's worktree records and `info/exclude`: two `worktree add`s (or
/// `prune`s) at once can read each other's half-written files and fail, and two exclude
/// updates can drop the user's lines.
// shortcut: one lock for every repo in this process; one core runs per user (`core.lock`), so
// that covers IGris's own calls. Make it per repo if worktree setup ever becomes a bottleneck.
static WORKTREE_LOCK: Mutex<()> = Mutex::new(());

fn worktree_lock() -> MutexGuard<'static, ()> {
    // The lock guards no data, so a panic while it was held leaves nothing to repair.
    WORKTREE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error("git {args} failed: {stderr}")]
    Git { args: String, stderr: String },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("not a valid task id: {0:?}")]
    BadTaskId(String),
    #[error("{} is a {kind}; only regular files are copied", .path.display())]
    NotAFile { path: PathBuf, kind: &'static str },
}

pub type Result<T> = std::result::Result<T, WorkspaceError>;

/// Runs git in `dir` with the repo's hooks off. Hooks are code a task may have changed, and
/// `worktree add`, `commit` and `merge` all run some.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        // An inherited GIT_DIR or GIT_INDEX_FILE would point every call at another repo.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()?;
    if !out.status.success() {
        return Err(WorkspaceError::Git {
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

/// NUL-separated path list from git (`-z`).
fn git_paths(dir: &Path, args: &[&str]) -> Result<Vec<PathBuf>> {
    let out = git(dir, args)?;
    Ok(out
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect())
}

fn check_task_id(task: &str) -> Result<()> {
    let ok = (1..=64).contains(&task.len())
        && !task.starts_with('-')
        && task.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    ok.then_some(())
        .ok_or_else(|| WorkspaceError::BadTaskId(task.to_owned()))
}

/// The repo's top folder.
pub fn toplevel(repo: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(repo, &["rev-parse", "--show-toplevel"])?))
}

/// Makes `.igris/worktrees/<task>` on a new branch `igris/<task>` from the current commit.
/// With `IncludeChanges`, the repo's changed and untracked (not ignored) files are copied in.
/// Every file in the new worktree has a single link (no hard link to anything outside).
pub fn create(repo: &Path, task: &str, choice: BaseChoice) -> Result<Worktree> {
    check_task_id(task)?;
    let top = toplevel(repo)?;
    let base = git(&top, &["rev-parse", "HEAD"])?;
    let rel = format!("{WORKTREES}/{task}");
    let branch = format!("igris/{task}");
    {
        let _lock = worktree_lock();
        exclude_igris(&top)?;
        Root::open(&top)?.create_dir_all(Path::new(WORKTREES))?;
        git(&top, &["worktree", "add", "-q", "-b", &branch, &rel, &base])?;
    }
    let path = top.join(&rel);
    if choice == BaseChoice::IncludeChanges {
        import_changes(&top, &path)?;
    }
    single_links(&path)?;
    Ok(Worktree { path, branch, base })
}

/// Adds `.igris/` to `.git/info/exclude` unless it is already there.
fn exclude_igris(top: &Path) -> Result<()> {
    let common = PathBuf::from(git(
        top,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    let root = Root::open(&common)?;
    root.create_dir_all(Path::new("info"))?;
    let file = Path::new("info/exclude");
    let mut text = match root.read(file) {
        Ok(mut f) => io::read_to_string(&mut f)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    if text.lines().any(|l| l.trim() == EXCLUDE_LINE) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(EXCLUDE_LINE);
    text.push('\n');
    io::Write::write_all(&mut root.write(file)?, text.as_bytes())?;
    Ok(())
}

/// Copies files that differ from HEAD (staged or not) and untracked, not ignored, files into
/// the worktree, and removes files deleted in the repo. Never touches the user's checkout.
fn import_changes(top: &Path, wt: &Path) -> Result<()> {
    let mut paths = git_paths(top, &["diff", "--name-only", "--no-renames", "-z", "HEAD"])?;
    paths.extend(git_paths(
        top,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    )?);
    paths.sort();
    paths.dedup();
    let (src, dst) = (Root::open(top)?, Root::open(wt)?);
    for rel in paths {
        match fs::symlink_metadata(top.join(&rel)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => match dst.remove_file(&rel) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            },
            Err(e) => return Err(e.into()),
            // shortcut: symlinks, FIFOs and other special files stop the import; copy links
            // as links if users need them.
            Ok(m) if !m.is_file() => {
                let kind = if m.is_symlink() {
                    "symlink"
                } else {
                    "special file"
                };
                return Err(WorkspaceError::NotAFile { path: rel, kind });
            }
            Ok(m) => {
                if let Some(parent) = rel.parent() {
                    dst.create_dir_all(parent)?;
                }
                let mut out = dst.write(&rel)?;
                io::copy(&mut src.read(&rel)?, &mut out)?;
                out.set_permissions(fs::Permissions::from_mode(m.mode() & 0o777))?;
            }
        }
    }
    Ok(())
}

/// Every regular file in the worktree gets `st_nlink == 1`: a file with more links (which a
/// sandboxed write could reach the other copy through) is recreated as an independent copy.
/// Returns the files it recreated.
pub fn single_links(wt: &Path) -> Result<Vec<PathBuf>> {
    let root = Root::open(wt)?;
    let mut fixed = Vec::new();
    let mut dirs = vec![PathBuf::new()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(wt.join(&dir))? {
            let entry = entry?;
            let rel = dir.join(entry.file_name());
            // The worktree's `.git` is a file pointing at the repo; git owns it.
            if dir.as_os_str().is_empty() && entry.file_name() == OsStr::new(".git") {
                continue;
            }
            let m = entry.metadata()?; // lstat: links are not followed
            if m.is_dir() {
                dirs.push(rel);
            } else if m.is_file() && m.nlink() != 1 {
                let mut data = Vec::new();
                io::Read::read_to_end(&mut root.read(&rel)?, &mut data)?;
                root.remove_file(&rel)?;
                let mut out = root.write(&rel)?;
                io::Write::write_all(&mut out, &data)?;
                out.set_permissions(fs::Permissions::from_mode(m.mode() & 0o777))?;
                fixed.push(rel);
            }
        }
    }
    Ok(fixed)
}

/// Commits everything in the worktree with hooks off. Returns the new commit, or `None` when
/// nothing changed.
pub fn commit(wt: &Path, message: &str) -> Result<Option<String>> {
    single_links(wt)?;
    git(wt, &["add", "-A"])?;
    if git(wt, &["status", "--porcelain"])?.is_empty() {
        return Ok(None);
    }
    git(wt, &["commit", "-q", "--no-verify", "-m", message])?;
    Ok(Some(git(wt, &["rev-parse", "HEAD"])?))
}

/// Commits only `path` (for example `igris.toml`), leaving anything else the user staged
/// staged and uncommitted.
pub fn commit_only(repo: &Path, path: &str, message: &str) -> Result<String> {
    let top = toplevel(repo)?;
    git(&top, &["add", "--intent-to-add", "--", path])?;
    git(
        &top,
        &[
            "commit",
            "-q",
            "--no-verify",
            "--only",
            "-m",
            message,
            "--",
            path,
        ],
    )?;
    git(&top, &["rev-parse", "HEAD"])
}

/// Merges `branch` into the checked-out branch of the main checkout. If git refuses or the
/// merge conflicts, the merge is aborted so the checkout is left as it was.
pub fn merge(repo: &Path, branch: &str) -> Result<String> {
    let top = toplevel(repo)?;
    if let Err(e) = git(
        &top,
        &["merge", "-q", "--no-ff", "--no-edit", "--no-verify", branch],
    ) {
        if git(&top, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_ok() {
            git(&top, &["merge", "--abort"])?;
        }
        return Err(e);
    }
    git(&top, &["rev-parse", "HEAD"])
}

/// Deletes the task's worktree folder (only beneath `.igris/worktrees/`) and git's record of
/// it. The branch stays.
pub fn remove(repo: &Path, task: &str) -> Result<()> {
    check_task_id(task)?;
    let top = toplevel(repo)?;
    Root::open(&top.join(WORKTREES))?.remove_dir_all(Path::new(task))?;
    let _lock = worktree_lock();
    git(&top, &["worktree", "prune"])?;
    Ok(())
}
