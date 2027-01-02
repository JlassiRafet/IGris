//! Every git call IGris makes: task worktrees under `.igris/worktrees/<task>` on branch
//! `igris/<task>`, commits and merges with the repo's hooks off, and removal through
//! `igris_sandbox::paths::Root`.

use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, openat};
use nix::sys::stat::{FchmodatFlags, Mode, SFlag, fchmod, fchmodat, fstat, fstatat};
use nix::unistd::{UnlinkatFlags, unlinkat};
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use igris_contracts::{BaseChoice, CommitView, DiffStat, Worktree};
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
    #[error("the task's base has submodule links, which agents can't be given yet: {0}")]
    Submodules(String),
    #[error("the agent left conflict markers in {0}")]
    Unresolved(String),
    #[error("the merge would overwrite files that are in no commit: {0}")]
    InTheWay(String),
}

pub type Result<T> = std::result::Result<T, WorkspaceError>;

/// Runs git in `dir` with the repo's hooks off. Hooks are code a task may have changed, and
/// `worktree add`, `commit` and `merge` all run some.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = raw(dir, args)?;
    if !out.status.success() {
        return Err(git_error(args, &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

fn git_error(args: &[&str], out: &std::process::Output) -> WorkspaceError {
    WorkspaceError::Git {
        args: args.join(" "),
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
    }
}

/// Like `git`, for commands whose exit code is an answer (0, 1) rather than only success.
fn git_code(dir: &Path, args: &[&str]) -> Result<(Option<i32>, String)> {
    let out = raw(dir, args)?;
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(git_error(args, &out));
    }
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).trim_end().to_owned(),
    ))
}

fn raw(dir: &Path, args: &[&str]) -> io::Result<std::process::Output> {
    base_command(dir).args(args).output()
}

/// git in `dir` with hooks and fsmonitor off (both are commands git would run). `-c` reaches
/// every git this one starts, nested repos included.
fn base_command(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        // An inherited GIT_DIR or GIT_INDEX_FILE would point every call at another repo.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

/// git for a task worktree through the host's own records of it, never through the
/// worktree's `.git`, which the agent can write.
fn wt_command(wt: &Path) -> Result<Command> {
    let admin = admin_dir(wt)?;
    let mut c = base_command(wt);
    c.arg(format!("--git-dir={}", admin.display()))
        .arg(format!("--work-tree={}", wt.display()));
    Ok(c)
}

fn wt_output(wt: &Path, args: &[&str]) -> Result<std::process::Output> {
    Ok(wt_command(wt)?.args(args).output()?)
}

fn wt_git(wt: &Path, args: &[&str]) -> Result<(Option<i32>, String)> {
    let out = wt_output(wt, args)?;
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(git_error(args, &out));
    }
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).trim_end().to_owned(),
    ))
}

fn wt_git_ok(wt: &Path, args: &[&str]) -> Result<String> {
    let out = wt_output(wt, args)?;
    if !out.status.success() {
        return Err(git_error(args, &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

/// The host's record (`<common dir>/worktrees/<name>`) of task worktree `wt`, found from the
/// host's side: `wt` must be `<repo>/.igris/worktrees/<task>`, and the record's `gitdir`
/// must name `wt/.git`.
fn admin_dir(wt: &Path) -> Result<PathBuf> {
    let task = wt.file_name().and_then(OsStr::to_str).unwrap_or_default();
    check_task_id(task)?;
    let top = wt
        .ancestors()
        .nth(3)
        .ok_or_else(|| WorkspaceError::BadTaskId(task.into()))?;
    if top.join(WORKTREES).join(task) != wt {
        return Err(WorkspaceError::BadTaskId(task.into()));
    }
    let common = PathBuf::from(git(
        top,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    let want = fs::canonicalize(wt)?.join(".git");
    for entry in fs::read_dir(common.join("worktrees"))? {
        let admin = entry?.path();
        match fs::read_to_string(admin.join("gitdir")) {
            Ok(s) if Path::new(s.trim_end()) == want => return Ok(admin),
            _ => {}
        }
    }
    Err(WorkspaceError::Git {
        args: "worktree".into(),
        stderr: format!("no worktree record for {}", wt.display()),
    })
}

/// The one file of the host's record of `wt` a task may see, so that the worktree's `.git`
/// link leads somewhere inside the sandbox: `commondir`, which only says `../..`.
pub fn link_marker(wt: &Worktree) -> Result<PathBuf> {
    Ok(fs::canonicalize(admin_dir(&wt.path)?)?.join("commondir"))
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
    let base = git(repo, &["rev-parse", "HEAD"])?;
    let wt = create_at(repo, task, &base)?;
    if choice == BaseChoice::IncludeChanges {
        import_changes(&toplevel(repo)?, &wt.path)?;
        single_links(&wt.path)?;
    }
    Ok(wt)
}

/// [`create`] from the commit `base`.
pub fn create_at(repo: &Path, task: &str, base: &str) -> Result<Worktree> {
    check_task_id(task)?;
    let top = toplevel(repo)?;
    let rel = format!("{WORKTREES}/{task}");
    let branch = format!("igris/{task}");
    {
        let _lock = worktree_lock();
        exclude_igris(&top)?;
        Root::open(&top)?.create_dir_all(Path::new(WORKTREES))?;
        git(&top, &["worktree", "add", "-q", "-b", &branch, &rel, base])?;
    }
    let path = top.join(&rel);
    single_links(&path)?;
    let base = base.to_owned();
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

/// A merge in a task's worktree that waits for its agent.
#[derive(Clone, Debug)]
pub struct Merging {
    /// A commit of the worktree as git left it, conflict markers included, which no branch
    /// points to: what the agent starts from.
    pub start: String,
    /// The commit that is being merged into the task's.
    pub theirs: String,
    /// The files in conflict, each with how.
    pub files: Vec<String>,
}

/// Whether a merge is under way in the worktree.
pub fn is_merging(wt: &Path) -> Result<bool> {
    Ok(admin_dir(wt)?.join("MERGE_HEAD").exists())
}

/// Merges `commit` into the task's worktree, leaving the conflicts in its files for the agent;
/// a merge already under way there is taken up as it is. The next [`commit`] ends it.
pub fn merge_into(wt: &Worktree, commit: &str) -> Result<Merging> {
    if !is_merging(&wt.path)? {
        let in_the_way = overwritten(&wt.path, commit)?;
        if !in_the_way.is_empty() {
            return Err(WorkspaceError::InTheWay(in_the_way.join(", ")));
        }
        let args = [
            "-c",
            "rerere.enabled=false",
            "-c",
            "merge.autoStash=false",
            "-c",
            "merge.conflictStyle=merge",
            "merge",
            "--no-commit",
            "--no-ff",
            commit,
        ];
        let out = wt_output(&wt.path, &args)?;
        if !is_merging(&wt.path)? {
            return Err(git_error(&args, &out));
        }
    }
    let tree = wt_git_ok(&wt.path, &["rev-parse", "--verify", "AUTO_MERGE^{tree}"])?;
    let args = ["commit-tree", &tree, "-p", "HEAD", "-p", "MERGE_HEAD", "-m"];
    let start = wt_git_ok(&wt.path, &[&args[..], &["merge with conflicts"]].concat())?;
    let files = unmerged(&wt.path)?
        .into_iter()
        .map(|(how, file)| match how.as_str() {
            "DU" => format!("{file} (you deleted it, they changed it)"),
            "UD" => format!("{file} (you changed it, they deleted it)"),
            "AU" | "UA" | "DD" => format!("{file} (renamed or added on one side)"),
            _ => format!("{file} (both changed it)"),
        })
        .collect();
    let theirs = wt_git_ok(&wt.path, &["rev-parse", "MERGE_HEAD"])?;
    Ok(Merging {
        start,
        theirs,
        files,
    })
}

/// The ignored files a merge of `commit` would overwrite: git keeps every other file that is in
/// no commit.
fn overwritten(wt: &Path, commit: &str) -> Result<Vec<String>> {
    let list = |args: &[&str]| -> Result<Vec<String>> {
        let files = wt_git_ok(wt, args)?;
        let files = files.split('\0').filter(|f| !f.is_empty());
        Ok(files.map(|f| f.trim_end_matches('/').to_owned()).collect())
    };
    let mut args = vec!["ls-files", "-z", "--others", "--ignored"];
    // A folder with nothing else in it is one entry.
    args.extend(["--exclude-standard", "--directory"]);
    let ignored = list(&args)?;
    // What git would write, wherever it puts it: a file can follow a folder one side renamed.
    let args = [
        "merge-tree",
        "--write-tree",
        "--no-messages",
        "HEAD",
        commit,
    ];
    let (_, merged) = wt_git(wt, &args)?;
    let merged = merged.lines().next().unwrap_or_default();
    let mut args = vec!["diff", "--name-only", "--no-renames", "--diff-filter=A"];
    args.extend(["-z", "HEAD", merged]);
    let mut added = list(&args)?;
    added.retain(|new| {
        ignored.iter().any(|old| {
            let (new, old) = (Path::new(new), Path::new(old));
            // Beneath an ignored folder only what is there already counts, or a file on the way.
            let taken = |p: &Path| match wt.join(p).symlink_metadata() {
                Ok(m) => p == new || !m.is_dir(),
                Err(_) => false,
            };
            old.starts_with(new)
                || new
                    .ancestors()
                    .take_while(|p| p.starts_with(old))
                    .any(taken)
        })
    });
    Ok(added)
}

/// The files a merge under way left in conflict, with git's two letters for how.
fn unmerged(wt: &Path) -> Result<Vec<(String, String)>> {
    let args = [
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--untracked-files=no",
        "--ignore-submodules=all",
    ];
    Ok(wt_git_ok(wt, &args)?
        .split('\0')
        .filter_map(|e| e.split_at_checked(2))
        .filter(|(how, _)| how.contains('U') || matches!(*how, "AA" | "DD"))
        .map(|(how, file)| (how.to_owned(), file[1..].to_owned()))
        .collect())
}

/// The files that a commit of the worktree would hold with this merge's markers still in them.
/// They are told by the names git puts after them, since a repo can choose their length. `HEAD`
/// is a name other text may use too: a file that had such a line on either side is left out.
fn unresolved(wt: &Path) -> Result<Vec<String>> {
    // Staged in a copy of the index, so exactly what would be committed is searched, and the
    // merge stays unfinished in the real one.
    let admin = admin_dir(wt)?;
    let index = admin.join("igris-index");
    fs::copy(admin.join("index"), &index)?;
    let git = |args: &[&str]| -> Result<String> {
        let out = wt_command(wt)?
            .env("GIT_INDEX_FILE", &index)
            .args(args)
            .output()?;
        if !matches!(out.status.code(), Some(0 | 1)) {
            return Err(git_error(args, &out));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    // Every file is read as text (`-a`): the agent could call one binary in `.gitattributes`.
    let holding = |line: &str, place: &str| -> Result<Vec<String>> {
        let files = git(&["grep", "-lzaE", "-e", line, place])?;
        let files = files.split('\0').filter(|f| !f.is_empty());
        Ok(files.map(str::to_owned).collect())
    };
    let find = || -> Result<Vec<String>> {
        git(&["-c", "diff.ignoreSubmodules=all", "add", "-A"])?;
        let theirs = wt_git_ok(wt, &["rev-parse", "MERGE_HEAD"])?;
        let mut left = holding(&format!("^>+ {theirs}"), "--cached")?;
        let ours = "^<{3,} HEAD(:.*)?[[:space:]]*$";
        let mut before = Vec::new();
        for commit in ["HEAD", "MERGE_HEAD"] {
            let files = holding(ours, commit)?;
            let names = files.iter().filter_map(|f| f.split_once(':'));
            before.extend(names.map(|(_, f)| f.to_owned()));
        }
        let now = holding(ours, "--cached")?;
        left.extend(now.into_iter().filter(|f| !before.contains(f)));
        left.sort();
        left.dedup();
        Ok(left)
    };
    let left = find();
    fs::remove_file(&index)?;
    left
}

/// Commits everything in the worktree with hooks off. Returns the new commit, or `None` when
/// nothing changed. Ends a merge under way there, unless conflict markers are left.
pub fn commit(wt: &Path, message: &str) -> Result<Option<String>> {
    // No repo of the agent's survives below the root: not committed as a submodule link, and
    // never stepped into by plain git a person runs in the worktree. First, so a folder the
    // agent made unlistable doesn't stop it.
    remove_nested_git(wt)?;
    single_links(wt)?;
    let merging = is_merging(wt)?;
    if merging {
        let left = unresolved(wt)?;
        if !left.is_empty() {
            return Err(WorkspaceError::Unresolved(left.join(", ")));
        }
    }
    // Never step into a nested repo: its config is the agent's.
    wt_git_ok(wt, &["-c", "diff.ignoreSubmodules=all", "add", "-A"])?;
    if !merging && wt_git(wt, &["diff", "--cached", "--quiet"])?.0 == Some(0) {
        return Ok(None);
    }
    wt_git_ok(
        wt,
        &[
            "-c",
            "diff.ignoreSubmodules=all",
            "commit",
            "-q",
            "--no-verify",
            "-m",
            message,
        ],
    )?;
    Ok(Some(wt_git_ok(wt, &["rev-parse", "HEAD"])?))
}

/// srt 0.0.83 keeps these names in the working folder unwritable, and leaves empty stand-ins
/// for missing ones while a child runs: the agent's git shouldn't list them as new.
const SRT_STAND_INS: &[&str] = &[
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".zshrc",
    ".zprofile",
    ".profile",
    ".ripgreprc",
    ".mcp.json",
    ".vscode",
    ".idea",
    ".claude/commands",
    ".claude/agents",
];

/// Removes the stand-ins a killed srt left in the worktree: the next one takes them for the
/// task's, and they would be committed. Those are empty and in no commit; the agent can't make
/// files with these names.
pub fn remove_stand_ins(wt: &Path) -> Result<()> {
    let root = Root::open(wt)?;
    let tracked = wt_git_ok(wt, &[&["ls-files", "-z", "--"][..], SRT_STAND_INS].concat())?;
    for name in SRT_STAND_INS {
        let left = fs::symlink_metadata(wt.join(name)).is_ok_and(|m| m.is_file() && m.len() == 0);
        if left && !tracked.split('\0').any(|t| t == *name) {
            root.remove_file(Path::new(name))?;
        }
    }
    Ok(())
}

/// Gives the task its own git (D128, D135) at `store` (in the task home, where the sandbox's
/// `GIT_DIR` points): a repo holding only the history of the task's base commit, on branch
/// `igris/<task>`, with the worktree as its work tree, an index matching the base, and no
/// remote, alternates, tags or other branches. The worktree's `.git` stays git's link to the
/// host's records, so git run in the worktree outside the sandbox never reads the agent's
/// store; the host never reads it either.
pub fn agent_store(wt: &Worktree, store: &Path) -> Result<()> {
    // Only a worktree the host has a record of.
    admin_dir(&wt.path)?;
    let top = wt
        .path
        .ancestors()
        .nth(3)
        .map(Path::to_owned)
        .unwrap_or_default();
    let utf8 = |p: &Path| {
        p.to_str().map(str::to_owned).ok_or_else(|| {
            WorkspaceError::Io(io::Error::other(format!("{} is not UTF-8", p.display())))
        })
    };
    let (store_arg, wt_arg) = (utf8(store)?, utf8(&wt.path)?);
    // A person's plain git in the worktree steps into a submodule folder, which the agent
    // could fill with a repo of its own: such a base isn't given to an agent yet.
    let links: Vec<String> = git(&top, &["ls-tree", "-r", "-z", &wt.base])?
        .split('\0')
        .filter(|e| e.starts_with("160000 "))
        .filter_map(|e| e.split_once('\t').map(|(_, p)| p.to_owned()))
        .collect();
    if !links.is_empty() {
        return Err(WorkspaceError::Submodules(links.join(", ")));
    }
    // A new folder, never one already there: an old store's config is the agent's, and a
    // link would lead elsewhere.
    fs::create_dir(store)?;
    git(&top, &["init", "-q", "--bare", "--template=", &store_arg])?;
    let in_store = |args: &[&str], work_tree: bool| -> Result<()> {
        let mut c = base_command(&top);
        c.arg(format!("--git-dir={store_arg}"));
        if work_tree {
            c.arg(format!("--work-tree={wt_arg}"));
        }
        let out = c.args(args).output()?;
        if !out.status.success() {
            return Err(git_error(args, &out));
        }
        Ok(())
    };
    let top_arg = utf8(&top)?;
    let refspec = format!("{}:refs/heads/{}", wt.base, wt.branch);
    in_store(&["config", "core.bare", "false"], false)?;
    in_store(&["config", "core.worktree", &wt_arg], false)?;
    // Version 2 gives any commit asked for; the base need not be a branch's.
    let fetch = ["-c", "protocol.version=2", "fetch", "-q", "--no-tags"];
    in_store(&[&fetch[..], &[&top_arg, &refspec]].concat(), false)?;
    in_store(
        &["symbolic-ref", "HEAD", &format!("refs/heads/{}", wt.branch)],
        false,
    )?;
    in_store(&["read-tree", &wt.base], true)?;
    // Commits made inside the sandbox stay there; IGris makes the task's real commit.
    in_store(&["config", "user.name", "IGris task"], false)?;
    in_store(&["config", "user.email", "task@igris.invalid"], false)?;
    let root = Root::open(store)?;
    root.create_dir_all(Path::new("info"))?;
    let mut exclude = String::new();
    for name in SRT_STAND_INS {
        exclude.push_str(&format!("/{name}\n"));
    }
    io::Write::write_all(
        &mut root.write(Path::new("info/exclude"))?,
        exclude.as_bytes(),
    )?;
    Ok(())
}

/// Removes what would make plain git a person runs in a subfolder of the worktree read a repo
/// of the agent's, and returns the paths removed, sorted: every entry named `.git` in any
/// letter case below the root (files, folders and links, never a link's target; at the root,
/// all but `.git` itself, git's link to the host's records), and the `HEAD` of any folder git
/// could take for a repo by its shape (`HEAD` beside `objects`, `refs` or `commondir` of any
/// kind). Walks by descriptor, so no path is too long, never into folder links, and makes
/// folders the owner can't list, enter or change so first. One failure doesn't stop the rest:
/// the first is returned once all else is done. Best effort for a folder the agent wrote
/// (D137): run after the agent has exited.
pub fn remove_nested_git(wt: &Path) -> Result<Vec<PathBuf>> {
    walk(wt, None)
}

/// For the walk after a run: the worktree's real path, and the worktree, whose base commit
/// says which links were there before the agent.
struct Links<'a> {
    root: PathBuf,
    wt: &'a Worktree,
}

fn walk(wt: &Path, links: Option<&Links>) -> Result<Vec<PathBuf>> {
    let fd = nix::fcntl::open(wt, dir_flags(), Mode::empty()).map_err(io::Error::from)?;
    let mut found = Vec::new();
    let mut errors = Vec::new();
    clean(fd, wt, links, &mut found, &mut errors);
    found.sort();
    match errors.into_iter().next() {
        Some(e) => Err(e.into()),
        None => Ok(found),
    }
}

/// The cleanup to run after every agent run, failed ones too, before anything else reads the
/// worktree (D137, D139): what `remove_nested_git` removes, and every link in the worktree
/// that leads out of it, to a folder, a file or a path that doesn't exist yet (any of them
/// can become a repo an agent made later), so plain git a person runs through such a link
/// never reads one. Kept: links that stay inside the worktree, and links the base commit
/// already has with the same target. Returns the paths removed, sorted.
pub fn clean_after_run(wt: &Worktree) -> Result<Vec<PathBuf>> {
    let links = Links {
        root: wt.path.canonicalize()?,
        wt,
    };
    walk(&wt.path, Some(&links))
}

fn dir_flags() -> OFlag {
    OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC
}

fn is_dir(parent: BorrowedFd, name: &OsStr) -> bool {
    fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)
        .is_ok_and(|st| SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT == SFlag::S_IFDIR)
}

/// Opens folder `name` beneath `parent` (never a link), giving its owner full access first if
/// that's what stops it. Only called after `is_dir`, with the agent gone.
fn open_child(parent: BorrowedFd, name: &OsStr) -> nix::Result<OwnedFd> {
    match openat(parent, name, dir_flags(), Mode::empty()) {
        Err(Errno::EACCES) => {
            let st = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
            let mode = Mode::from_bits_truncate(st.st_mode) | Mode::S_IRWXU;
            fchmodat(parent, name, mode, FchmodatFlags::NoFollowSymlink)
                .or_else(|_| fchmodat(parent, name, mode, FchmodatFlags::FollowSymlink))?;
            openat(parent, name, dir_flags(), Mode::empty())
        }
        r => r,
    }
}

fn own(fd: &OwnedFd) -> nix::Result<()> {
    let mode = Mode::from_bits_truncate(fstat(fd)?.st_mode);
    if !mode.contains(Mode::S_IRWXU) {
        fchmod(fd, mode | Mode::S_IRWXU)?;
    }
    Ok(())
}

/// The folder's entries, read once through its own descriptor (no shared copy of it), and
/// the folder, whose descriptor the caller goes on using.
fn list(fd: OwnedFd) -> nix::Result<(Dir, Vec<OsString>)> {
    use std::os::unix::ffi::OsStrExt;
    let mut dir = Dir::from_fd(fd)?;
    let names = dir
        .iter()
        .map(|e| e.map(|e| OsStr::from_bytes(e.file_name().to_bytes()).to_owned()))
        .filter(|n| !matches!(n.as_ref().map(|n| n.as_bytes()), Ok(b".") | Ok(b"..")))
        .collect::<nix::Result<_>>()?;
    Ok((dir, names))
}

/// One folder of the walk: its entries, read once, and how far the walk got through them.
struct Level {
    path: PathBuf,
    names: Vec<OsString>,
    next: usize,
    /// The folder's device and inode, to check the way back up leads to it.
    id: (u64, u64),
    /// Everything in it goes, then the folder itself (inside a `.git` folder).
    removing: bool,
    /// The folder is a `.git` folder: named in the result once it's gone.
    report: bool,
}

fn identity(dir: &Dir) -> nix::Result<(u64, u64)> {
    let st = fstat(dir)?;
    // `st_dev` is signed on macOS.
    #[allow(clippy::unnecessary_cast)]
    Ok((st.st_dev as u64, st.st_ino as u64))
}

/// Gives the folder's owner full access, lists it, and keeps it as the current folder.
fn enter(fd: OwnedFd, path: PathBuf, removing: bool, report: bool) -> nix::Result<(Dir, Level)> {
    own(&fd)?;
    let (dir, names) = list(fd)?;
    let id = identity(&dir)?;
    let level = Level {
        path,
        names,
        next: 0,
        id,
        removing,
        report,
    };
    Ok((dir, level))
}

/// The walk behind `remove_nested_git` and `clean_after_run`. It holds one folder open at a
/// time, going back up through `..` (checked against the folder it left), so no depth is too
/// deep; it runs with the agent gone, so nothing moves the folders meanwhile.
fn clean(
    fd: OwnedFd,
    root: &Path,
    links: Option<&Links>,
    found: &mut Vec<PathBuf>,
    errors: &mut Vec<io::Error>,
) {
    let (mut cur, first) = match enter(fd, root.to_owned(), false, false) {
        Ok(l) => l,
        Err(e) => return fail(errors, e, root),
    };
    let mut stack = vec![first];
    while let Some(top) = stack.last_mut() {
        if top.next == top.names.len() {
            let done = stack.pop().expect("a level");
            let Some(parent) = stack.last() else { break };
            let up = openat(cur.as_fd(), "..", dir_flags(), Mode::empty())
                .and_then(Dir::from_fd)
                .and_then(|d| match identity(&d)? == parent.id {
                    true => Ok(d),
                    false => Err(Errno::ESTALE),
                });
            cur = match up {
                Ok(d) => d,
                // Lost the way back up: stop rather than act on the wrong folder.
                Err(e) => return fail(errors, e, &parent.path),
            };
            if done.removing {
                let name = done.path.file_name().expect("a named folder");
                match unlinkat(cur.as_fd(), name, UnlinkatFlags::RemoveDir) {
                    Ok(()) if done.report => found.push(done.path),
                    // Already gone: something else removed it after the listing.
                    Ok(()) | Err(Errno::ENOENT) => {}
                    Err(e) => fail(errors, e, &done.path),
                }
            }
            continue;
        }
        let name = top.names[top.next].clone();
        top.next += 1;
        let at = top.path.join(&name);
        let dir = cur.as_fd();
        let removing = top.removing;
        let is_git = name.eq_ignore_ascii_case(".git") && !(stack.len() == 1 && name == ".git");
        let descend = if removing || is_git {
            if is_dir(dir, &name) {
                Some((true, is_git && !removing))
            } else {
                match unlinkat(dir, name.as_os_str(), UnlinkatFlags::NoRemoveDir) {
                    Ok(()) if !removing => found.push(at.clone()),
                    Ok(()) | Err(Errno::ENOENT) => {}
                    Err(e) => fail(errors, e, &at),
                }
                None
            }
        } else if let Some(links) = links
            && is_link(dir, &name)
        {
            if leaves(&at, links) {
                match unlinkat(dir, name.as_os_str(), UnlinkatFlags::NoRemoveDir) {
                    Ok(()) => found.push(at.clone()),
                    Err(e) => fail(errors, e, &at),
                }
            }
            None
        } else if is_dir(dir, &name) {
            Some((false, false))
        } else {
            None
        };
        let Some((removing, report)) = descend else {
            continue;
        };
        let child = open_child(dir, &name).and_then(|fd| enter(fd, at.clone(), removing, report));
        match child {
            Ok((d, mut level)) => {
                if !removing {
                    bare_head(&d, root, &mut level, found, errors);
                }
                cur = d;
                stack.push(level);
            }
            Err(e) => fail(errors, e, &at),
        }
    }
}

/// Takes `HEAD` from a folder git could take for a repo by its shape: `HEAD` (not a folder)
/// beside `objects`, `refs` or `commondir` of any kind, each name in any letter case (a
/// case-insensitive disk opens `head` as `HEAD`), unless the folder is the user's own: the
/// commit tracks it and nothing in it changed (a test fixture).
fn bare_head(
    dir: &Dir,
    root: &Path,
    level: &mut Level,
    found: &mut Vec<PathBuf>,
    errors: &mut Vec<io::Error>,
) {
    let has = |n: &str| level.names.iter().any(|x| x.eq_ignore_ascii_case(n));
    if !(has("objects") || has("refs") || has("commondir")) {
        return;
    }
    let heads: Vec<OsString> = level
        .names
        .iter()
        .filter(|n| n.eq_ignore_ascii_case("HEAD") && !is_dir(dir.as_fd(), n))
        .cloned()
        .collect();
    if heads.is_empty() || untouched(root, &level.path) {
        return;
    }
    for name in heads {
        let at = level.path.join(&name);
        match unlinkat(dir.as_fd(), name.as_os_str(), UnlinkatFlags::NoRemoveDir) {
            Ok(()) => found.push(at),
            Err(Errno::ENOENT) => {}
            Err(e) => fail(errors, e, &at),
        }
        level.names.retain(|n| *n != name);
    }
}

/// Whether worktree `root`'s commit tracks folder `path` and nothing in it changed, judged
/// by IGris's own git through the host's record: each tracked file there hashes, as git
/// would store it, to the committed blob (not git's quick check of sizes and times, which
/// the user's config can loosen), each tracked link reads its committed target, no other
/// link lies on the way, and nothing new or ignored is there. Anything else, or any doubt,
/// counts as changed.
fn untouched(root: &Path, path: &Path) -> bool {
    let Some(rel) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
        return false;
    };
    let tree = [
        "--literal-pathspecs",
        "ls-tree",
        "-r",
        "-z",
        "HEAD",
        "--",
        rel,
    ];
    let Ok(listing) = wt_git_ok(root, &tree) else {
        return false;
    };
    if listing.is_empty() {
        return false;
    }
    let (mut files, mut oids) = (Vec::new(), Vec::new());
    for entry in listing.split('\0').filter(|e| !e.is_empty()) {
        let Some((meta, file)) = entry.split_once('\t') else {
            return false;
        };
        let meta: Vec<&str> = meta.split(' ').collect();
        if meta.len() != 3 {
            return false;
        }
        let full = root.join(file);
        let linked_above = full
            .ancestors()
            .skip(1)
            .take_while(|a| a.starts_with(path))
            .any(|a| fs::symlink_metadata(a).map_or(true, |m| m.file_type().is_symlink()));
        if linked_above {
            return false;
        }
        match meta[0] {
            "100644" | "100755" => {
                if fs::symlink_metadata(&full).map_or(true, |m| !m.is_file()) {
                    return false;
                }
                files.push(file.to_owned());
                oids.push(meta[2].to_owned());
            }
            "120000" => {
                let target = wt_git_ok(root, &["cat-file", "blob", meta[2]]);
                let same =
                    fs::read_link(&full).is_ok_and(|t| target.is_ok_and(|b| Path::new(&b) == t));
                if !same {
                    return false;
                }
            }
            _ => return false,
        }
    }
    // As `git add` would store them (line endings and the like applied), in batches.
    for (files, oids) in files.chunks(200).zip(oids.chunks(200)) {
        let mut hash = vec!["hash-object", "--"];
        hash.extend(files.iter().map(String::as_str));
        let same =
            wt_git_ok(root, &hash).is_ok_and(|o| o.lines().eq(oids.iter().map(String::as_str)));
        if !same {
            return false;
        }
    }
    let status = [
        "--literal-pathspecs",
        "status",
        "--porcelain",
        "-z",
        "--untracked-files=all",
        "--ignored",
        "--",
        rel,
    ];
    wt_git_ok(root, &status).is_ok_and(|o| o.is_empty())
}

fn is_link(parent: BorrowedFd, name: &OsStr) -> bool {
    fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)
        .is_ok_and(|st| SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT == SFlag::S_IFLNK)
}

/// Whether the link at `at` leads out of the worktree (or can't be followed), and isn't one
/// the base commit has with the same target.
fn leaves(at: &Path, links: &Links) -> bool {
    let mut hops = 40;
    let out = match follow(at, &mut hops) {
        Some(t) if t.starts_with(&links.root) => false,
        Some(_) | None => true,
    };
    out && !in_base(links.wt, at)
}

/// Whether the base commit has a link at `at`'s place reading exactly what `at` reads.
fn in_base(wt: &Worktree, at: &Path) -> bool {
    let (Some(rel), Ok(target)) = (
        at.strip_prefix(&wt.path).ok().and_then(Path::to_str),
        fs::read_link(at),
    ) else {
        return false;
    };
    let args = ["--literal-pathspecs", "ls-tree", "-z", &wt.base, "--", rel];
    let Ok(entry) = wt_git_ok(&wt.path, &args) else {
        return false;
    };
    let Some((meta, path)) = entry.trim_end_matches('\0').split_once('\t') else {
        return false;
    };
    let meta: Vec<&str> = meta.split(' ').collect();
    if path != rel || meta.len() != 3 || meta[0] != "120000" {
        return false;
    }
    wt_git_ok(&wt.path, &["cat-file", "blob", meta[2]]).is_ok_and(|t| Path::new(&t) == target)
}

/// The path `p` leads to, every link on the way followed, where its end may not exist yet:
/// the part that exists, resolved, then the rest as written. `None` past 40 links or when a
/// part can't be read.
fn follow(p: &Path, hops: &mut u32) -> Option<PathBuf> {
    use std::path::Component;
    let mut out = PathBuf::from("/");
    for c in p.components() {
        match c {
            Component::RootDir => out = PathBuf::from("/"),
            Component::CurDir => {}
            // `out` holds no links, so its parent is the real one.
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => {
                let next = out.join(n);
                match fs::symlink_metadata(&next) {
                    Ok(m) if m.file_type().is_symlink() => {
                        *hops = hops.checked_sub(1)?;
                        let t = fs::read_link(&next).ok()?;
                        out = follow(&out.join(t), hops)?;
                    }
                    Ok(_) => out = next,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => out = next,
                    Err(_) => return None,
                }
            }
            Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

fn fail(errors: &mut Vec<io::Error>, e: nix::Error, at: &Path) {
    errors.push(io::Error::other(format!("{}: {e}", at.display())));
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

/// The main checkout's branch and its commit, or `None` when `HEAD` is detached.
pub fn current_branch(repo: &Path) -> Result<Option<(String, String)>> {
    let top = toplevel(repo)?;
    let (code, name) = git_code(&top, &["symbolic-ref", "-q", "--short", "HEAD"])?;
    if code != Some(0) {
        return Ok(None);
    }
    Ok(Some((
        name,
        git(&top, &["rev-parse", "--verify", "HEAD^{commit}"])?,
    )))
}

/// The commit at the tip of local branch `branch`.
pub fn tip(repo: &Path, branch: &str) -> Result<String> {
    git(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )
}

/// The user's check for a repo, from their git config. Files that config includes don't count:
/// one of them can be in the repo, where an agent can change it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserCheck {
    /// `igris.check`, run with `sh -c`.
    pub command: String,
    /// What it may read besides the system ([`tool_folders`]).
    pub read: Vec<PathBuf>,
}

pub fn user_check(repo: &Path) -> Result<Option<UserCheck>> {
    let command = setting(repo, "igris.check", &["--get"])?.pop();
    let command = command.unwrap_or_default();
    if command.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(UserCheck {
        command,
        read: tool_folders(repo)?,
    }))
}

/// `igris.read`, any number of times: folders outside the system's own that a repo's tasks may
/// read, their agent and their check. From the user's git config as [`user_check`] is.
pub fn tool_folders(repo: &Path) -> Result<Vec<PathBuf>> {
    let folders = setting(repo, "igris.read", &["--type=path", "--get-all"])?;
    Ok(folders.into_iter().map(PathBuf::from).collect())
}

/// The values of `key` as the user wrote them, to the last space.
fn setting(repo: &Path, key: &str, how: &[&str]) -> Result<Vec<String>> {
    let args = [&["config", "--no-includes", "-z"], how, &[key]].concat();
    let out = raw(repo, &args)?;
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(git_error(&args, &out));
    }
    let values = String::from_utf8(out.stdout)
        .map_err(|_| io::Error::other(format!("{key} in your git config is not UTF-8")))?;
    Ok(values.split_terminator('\0').map(str::to_owned).collect())
}

/// Checks `commit` out into the empty folder `dir`, with a git store of its own at the new
/// path `store`: nothing it shares with the user's repo, and none of their git settings.
pub fn checkout(repo: &Path, commit: &str, dir: &Path, store: &Path) -> Result<()> {
    let utf8 = |p: &Path| {
        p.to_str().map(str::to_owned).ok_or_else(|| {
            WorkspaceError::Io(io::Error::other(format!("{} is not UTF-8", p.display())))
        })
    };
    let run = |args: &[&str]| -> Result<()> {
        let out = base_command(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()?;
        if !out.status.success() {
            return Err(git_error(args, &out));
        }
        Ok(())
    };
    let format = git(repo, &["rev-parse", "--show-object-format"])?;
    let store = format!("--separate-git-dir={}", utf8(store)?);
    let format = format!("--object-format={format}");
    run(&["init", "-q", "--template=", &store, &format])?;
    run(&["fetch", "-q", "--no-tags", "--", &utf8(repo)?, commit])?;
    run(&["checkout", "-q", "--detach", commit])
}

/// The id of a commit's files: two commits share it only if all their files are the same.
pub fn tree(repo: &Path, commit: &str) -> Result<String> {
    git(
        repo,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
    )
}

/// Whether commit `a` is an ancestor of (or equal to) commit `b`.
pub fn is_ancestor(repo: &Path, a: &str, b: &str) -> Result<bool> {
    Ok(git_code(repo, &["merge-base", "--is-ancestor", a, b])?.0 == Some(0))
}

/// The user's commit last merged into a task's branch, whose tip is `tip`; `base` if none was.
pub fn last_merged(repo: &Path, base: &str, tip: &str) -> Result<String> {
    let range = format!("{base}..{tip}");
    let args = ["log", "-1", "--merges", "--first-parent", "--format=%P"];
    let parents = git(repo, &[&args[..], &[&range]].concat())?;
    let merged = parents.split(' ').next_back().filter(|p| !p.is_empty());
    Ok(merged.unwrap_or(base).to_owned())
}

/// The files that stop a merge of `task` into `target`; none when git can merge them.
pub fn conflicts(repo: &Path, target: &str, task: &str) -> Result<Vec<String>> {
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        "-z",
        target,
        task,
    ];
    let (_, out) = git_code(repo, &args)?;
    // First the id of the tree.
    let files = out.split('\0').skip(1).filter(|f| !f.is_empty());
    Ok(files.map(str::to_owned).collect())
}

/// Builds the merge of `task` into `target` as a commit with parents `target` then `task`,
/// without touching any branch, index or working tree. `None` when the two conflict.
pub fn merge_commit(
    repo: &Path,
    target: &str,
    task: &str,
    message: &str,
) -> Result<Option<String>> {
    let (code, out) = git_code(repo, &["merge-tree", "--write-tree", target, task])?;
    if code != Some(0) {
        return Ok(None);
    }
    let tree = out.lines().next().unwrap_or_default().to_owned();
    Ok(Some(git(
        repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            target,
            "-p",
            task,
            "-m",
            message,
        ],
    )?))
}

/// Moves the main checkout's branch to `commit`, only as a fast-forward. If git refuses (not
/// a fast-forward, local changes in the way), nothing changes.
pub fn fast_forward(repo: &Path, commit: &str) -> Result<String> {
    let top = toplevel(repo)?;
    // git's own reason is the useful part; the command line would only repeat the commit id.
    git(&top, &["merge", "-q", "--ff-only", "--no-verify", commit]).map_err(|e| match e {
        WorkspaceError::Git { stderr, .. } => WorkspaceError::Git {
            args: "merge --ff-only".into(),
            stderr,
        },
        e => e,
    })?;
    git(&top, &["rev-parse", "HEAD"])
}

/// One file `from..to` touches. A rename shows as a delete and an add.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    /// The file stayed but its mode changed (the executable bit, or a file became a link).
    pub mode_changed: bool,
}

pub fn changes(repo: &Path, from: &str, to: &str) -> Result<Vec<Change>> {
    let out = git(
        repo,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            from,
            to,
        ],
    )?;
    // Each entry is ":<old mode> <new mode> <old id> <new id> <status>" then the path.
    let mut fields = out.split('\0');
    let mut list = vec![];
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        let m: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let (old, new) = (m.first().copied(), m.get(1).copied());
        list.push(Change {
            path: path.to_owned(),
            mode_changed: old != new && old != Some("000000") && new != Some("000000"),
        });
    }
    Ok(list)
}

/// The patch `from..to`, only for `paths` when any are given (taken literally, never as
/// pathspec magic). Plain text: no colour, and no external diff or textconv program, which the
/// repo's own config could name.
pub fn diff(repo: &Path, from: &str, to: &str, paths: &[String]) -> Result<String> {
    let mut args = vec![
        "--literal-pathspecs",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-relative",
        "-M",
        from,
        to,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    git(repo, &args)
}

/// The change `from..to` as a patch `git apply` takes whole, whatever the files hold and whatever
/// the user's git config says a diff looks like.
pub fn patch(repo: &Path, from: &str, to: &str) -> Result<Vec<u8>> {
    let args = [
        "diff-tree",
        "-r",
        "-p",
        "--binary",
        "--full-index",
        "--no-renames",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-relative",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        from,
        to,
    ];
    let out = raw(repo, &args)?;
    if !out.status.success() {
        return Err(git_error(&args, &out));
    }
    Ok(out.stdout)
}

/// What a land card shows of `commit`. The short id is git's own (`rev-parse --short`), so
/// git lengthens it when fewer digits would name more than one object.
pub fn commit_view(repo: &Path, commit: &str) -> Result<CommitView> {
    let short = git(repo, &["rev-parse", "--short", commit])?;
    let out = git(
        repo,
        &[
            "show",
            "-s",
            "--no-show-signature",
            "--format=%s%x00%an <%ae>%x00%aI%x00%cn <%ce>%x00%cI%x00%P%x00%B",
            commit,
        ],
    )?;
    let mut f = out.splitn(7, '\0').map(str::to_owned);
    let mut next = || f.next().unwrap_or_default();
    Ok(CommitView {
        short,
        subject: next(),
        author: next(),
        author_date: next(),
        committer: next(),
        committer_date: next(),
        parents: next().split_whitespace().map(str::to_owned).collect(),
        message: next().trim_end().to_owned(),
    })
}

/// The size of `from..to`: lines for text files, and the changes that aren't text.
pub fn diff_stat(repo: &Path, from: &str, to: &str) -> Result<DiffStat> {
    let opts = [
        "-z",
        "-M",
        "--no-relative",
        "--no-ext-diff",
        "--no-textconv",
    ];
    let mut s = DiffStat::default();
    let numstat = git(
        repo,
        &[&["diff", "--numstat"][..], &opts, &[from, to]].concat(),
    )?;
    // Each entry is "<added>\t<deleted>\t<path>", or "<added>\t<deleted>\t" then two paths for
    // a rename; a binary file shows "-" for both counts.
    let mut f = numstat.split('\0').filter(|x| !x.is_empty());
    while let Some(entry) = f.next() {
        let mut cols = entry.splitn(3, '\t');
        let (added, deleted, path) = (cols.next(), cols.next(), cols.next());
        if path == Some("") {
            f.next();
            f.next();
        }
        s.files += 1;
        match (
            added.and_then(|a| a.parse::<u64>().ok()),
            deleted.and_then(|d| d.parse::<u64>().ok()),
        ) {
            (Some(a), Some(d)) => {
                s.insertions += a;
                s.deletions += d;
            }
            _ => s.binary += 1,
        }
    }
    let raw = git(repo, &[&["diff", "--raw"][..], &opts, &[from, to]].concat())?;
    // Each entry is ":<old mode> <new mode> <old id> <new id> <status>", then one path, or two
    // for a rename or copy.
    let mut f = raw.split('\0').filter(|x| !x.is_empty());
    while let Some(meta) = f.next() {
        let m: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let status = m.get(4).copied().unwrap_or_default();
        f.next();
        match status.chars().next() {
            Some('R') => {
                s.renamed += 1;
                f.next();
            }
            Some('C') => {
                f.next();
            }
            Some('D') => s.deleted += 1,
            _ => {}
        }
        if m[0] != m.get(1).copied().unwrap_or_default()
            && m[0] != "000000"
            && m.get(1) != Some(&"000000")
        {
            s.mode_changed += 1;
        }
    }
    Ok(s)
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

/// Clears what a [`create_at`] that was cut off left of a task's worktree and its branch, so it
/// can be made again. Only for a task no agent has run in.
pub fn discard(repo: &Path, task: &str) -> Result<()> {
    check_task_id(task)?;
    let top = toplevel(repo)?;
    let rel = format!("{WORKTREES}/{task}");
    // git locks a worktree while it makes it, and keeps its record then.
    let _ = raw(&top, &["worktree", "unlock", &rel])?;
    if top.join(&rel).exists() {
        remove(repo, task)?;
    } else {
        git(&top, &["worktree", "prune"])?;
    }
    let branch = format!("igris/{task}");
    if !git(&top, &["branch", "--list", &branch])?.is_empty() {
        git(&top, &["branch", "-q", "-D", &branch])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_takes_paths_literally() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let g = |args: &[&str]| git(r, args).unwrap();
        g(&["init", "-q", "-b", "main"]);
        g(&["config", "user.name", "Test"]);
        g(&["config", "user.email", "test@example.invalid"]);
        g(&["config", "commit.gpgsign", "false"]);
        g(&["commit", "-q", "--allow-empty", "-m", "init"]);
        let base = g(&["rev-parse", "HEAD"]);
        // As pathspec magic, ":!x" would mean "everything except x".
        std::fs::write(r.join(":!x"), "magic\n").unwrap();
        std::fs::write(r.join("other.txt"), "other\n").unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-q", "-m", "two files"]);
        let d = diff(r, &base, "HEAD", &[":!x".into()]).unwrap();
        assert!(d.contains("+magic"), "{d}");
        assert!(!d.contains("other"), "{d}");
        let all = diff(r, &base, "HEAD", &[]).unwrap();
        assert!(all.contains("+magic") && all.contains("+other"));
    }
}
