//! The few git commands IGRIS runs itself (the agents run their own).

use std::path::{Path, PathBuf};
use std::process::Command;

/// Run `git -C <dir> <args>`; the error is git's own message.
pub fn run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Files that are modified, staged or untracked, as `XY path` (`??` is untracked). Read with
/// `-z`, so a name with a space or non-ASCII characters comes through as it is on disk.
pub fn dirty_files(dir: &Path) -> Result<Vec<String>, String> {
    // `-unormal`: a repository's own `status.showUntrackedFiles=no` must not hide new files.
    let out = run(dir, &["status", "--porcelain", "-z", "-unormal"])?;
    let mut entries = out.split('\0').filter(|e| !e.is_empty());
    let mut files = Vec::new();
    while let Some(e) = entries.next() {
        if e.len() >= 4 && e[..2].contains(['R', 'C']) {
            entries.next(); // a rename or copy is followed by the original path
        }
        files.push(e.to_string());
    }
    files.extend(hidden_changes(dir)?);
    Ok(files)
}

/// Files whose changes `git status` is told to ignore (`--skip-worktree`, `--assume-unchanged`) but
/// that differ from HEAD on disk: content, a deletion, a link in place of a file, or the executable
/// bit. A sparse checkout's excluded files (`--skip-worktree`) are not on disk, so they do not count.
fn hidden_changes(dir: &Path) -> Result<Vec<String>, String> {
    let on = |key: &str| run(dir, &["config", "--bool", key]).map_or(true, |v| v.trim() != "false");
    let (filemode, symlinks) = (on("core.filemode"), on("core.symlinks"));
    let listed = run(dir, &["ls-files", "-v", "-z"])?;
    let mut changed = Vec::new();
    for e in listed.split('\0').filter(|e| e.len() > 2) {
        let (tag, path) = (e.as_bytes()[0], &e[2..]);
        // `S` is skip-worktree, a lowercase tag assume-unchanged (`s`: both).
        let sparse = tag.eq_ignore_ascii_case(&b'S');
        if !sparse && !tag.is_ascii_lowercase() {
            continue;
        }
        let Ok(meta) = dir.join(path).symlink_metadata() else {
            if !sparse {
                changed.push(format!(" D {path}"));
            }
            continue;
        };
        let Some((mode, blob)) = head_entry(dir, path) else {
            continue;
        };
        let disk_mode = if meta.is_symlink() {
            "120000"
        } else if meta.is_file() && filemode && is_executable(&meta) {
            "100755"
        } else if meta.is_file() {
            "100644"
        } else {
            continue; // a folder or a submodule: not a file git hides here
        };
        // Without symlink support git writes a link as a plain file holding its target.
        let head_mode = match mode.as_str() {
            "120000" if !symlinks => "100644",
            m if filemode || m == "120000" => m,
            _ => "100644",
        };
        let same_content = if meta.is_symlink() && symlinks {
            std::fs::read_link(dir.join(path))
                .ok()
                .map(|t| t.to_string_lossy().into_owned())
                == run(dir, &["cat-file", "blob", &blob]).ok()
        } else {
            run(dir, &["hash-object", "--", path]).is_ok_and(|h| h.trim() == blob)
        };
        if disk_mode != head_mode || !same_content {
            changed.push(format!(" M {path}"));
        }
    }
    Ok(changed)
}

/// `(mode, blob id)` of a path in HEAD, or `None` when HEAD does not have it or it is a submodule.
fn head_entry(dir: &Path, path: &str) -> Option<(String, String)> {
    // A name like `:(literal)x` must not be read as pathspec magic.
    let out = run(
        dir,
        &["--literal-pathspecs", "ls-tree", "-z", "HEAD", "--", path],
    )
    .ok()?;
    let mut f = out.split('\t').next()?.split(' ');
    let (mode, kind, blob) = (f.next()?, f.next()?, f.next()?);
    (kind == "blob").then(|| (mode.to_string(), blob.to_string()))
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &std::fs::Metadata) -> bool {
    false
}

/// The copies the app makes before it rewrites `igris.toml` (`igris.toml.bak`, `igris.toml.bak.N`),
/// untracked, and told to stay out of commits: they must not block a run, doctor or merge.
fn is_config_backup(entry: &str) -> bool {
    entry.strip_prefix("?? igris.toml.bak").is_some_and(|n| {
        n.is_empty()
            || n.strip_prefix('.')
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
    })
}

pub fn is_dirty(dir: &Path) -> Result<bool, String> {
    Ok(dirty_files(dir)?.iter().any(|e| !is_config_backup(e)))
}

/// Files that differ between `base` and the commit the work tree stands on: what would land.
pub fn changed_files(dir: &Path, base: &str) -> Result<Vec<String>, String> {
    changed_files_at(dir, base, "HEAD")
}

pub fn changed_files_at(dir: &Path, base: &str, head: &str) -> Result<Vec<String>, String> {
    // `--`: a file or folder named like the base branch must not make the revision ambiguous.
    // `-z` keeps unusual names literal (no quoting); `--no-renames` lists both ends of a move, so a
    // file leaving a risky folder is still seen.
    Ok(run(
        dir,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            base,
            head,
            "--",
        ],
    )?
    .split('\0')
    .filter(|l| !l.is_empty())
    .map(String::from)
    .collect())
}

/// The commit the work tree stands on.
pub fn head(dir: &Path) -> Result<String, String> {
    run(dir, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string())
}

pub fn toplevel(dir: &Path) -> Result<PathBuf, String> {
    run(dir, &["rev-parse", "--show-toplevel"]).map(|s| native(s.trim(), cfg!(windows)))
}

/// A path git printed, with this platform's separator: git prints `/` on Windows too (a share as
/// `//server/share`), and a path joined to it then mixes both.
fn native(path: &str, windows: bool) -> PathBuf {
    if windows {
        PathBuf::from(path.replace('/', "\\"))
    } else {
        PathBuf::from(path)
    }
}

/// The branch HEAD is on, by its own name (`rev-parse --abbrev-ref` prints `heads/x` when a tag is
/// also called `x`); `HEAD` on a detached HEAD.
pub fn current_branch(dir: &Path) -> Result<String, String> {
    // Still an error outside a repository, as before.
    run(dir, &["rev-parse", "--git-dir"])?;
    Ok(run(dir, &["symbolic-ref", "--quiet", "HEAD"])
        .ok()
        .and_then(|b| b.trim().strip_prefix("refs/heads/").map(String::from))
        .unwrap_or_else(|| "HEAD".to_string()))
}

/// The branch tasks start from: the remote's default, else the first of main, master, trunk or
/// develop that exists, else the branch the repository is on. `None` outside a repository (or on a
/// detached HEAD with none of those).
pub fn default_branch(dir: &Path) -> Option<String> {
    // `--verify` first: a dangling origin/HEAD still names its branch, which may not exist.
    if run(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "refs/remotes/origin/HEAD",
        ],
    )
    .is_ok()
        // The full name: `--short` prints `remotes/origin/x` when a local branch is named `origin/x`.
        && let Ok(r) = run(dir, &["symbolic-ref", "refs/remotes/origin/HEAD"])
        && let Some(b) = r.trim().strip_prefix("refs/remotes/origin/")
        && has_branch(dir, b)
    {
        return Some(b.to_string());
    }
    ["main", "master", "trunk", "develop"]
        .into_iter()
        .find(|b| has_branch(dir, b))
        .map(String::from)
        .or_else(|| {
            // symbolic-ref, not rev-parse: it also names the branch of a repository with no commit.
            // The full name: `--short` prints `heads/x` when a tag is also called `x`.
            run(dir, &["symbolic-ref", "--quiet", "HEAD"])
                .ok()
                .and_then(|b| b.trim().strip_prefix("refs/heads/").map(String::from))
                .filter(|b| !b.is_empty())
        })
}

pub fn has_branch(dir: &Path, name: &str) -> bool {
    run(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{name}"),
        ],
    )
    .is_ok()
}

/// A repository id that survives a rename of its folder: the first root commit of `base_ref` (the
/// branch work lands on, so checking out another branch does not change it). `unknown` when git
/// cannot say; it is a label for the history, not a secret or a proof of identity.
pub fn repo_id(repo: &Path, base_ref: &str) -> String {
    let roots = run(repo, &["rev-list", "--max-parents=0", base_ref]).unwrap_or_default();
    let mut roots: Vec<&str> = roots
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    roots.sort_unstable();
    roots
        .first()
        .map_or_else(|| "unknown".to_string(), |r| format!("root:{r}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn a_path_git_prints_gets_one_separator_on_windows_shares_included() {
        assert_eq!(
            native("//server/share/repo", true),
            PathBuf::from(r"\\server\share\repo")
        );
        assert_eq!(
            native("C:/Users/u/repo", true),
            PathBuf::from(r"C:\Users\u\repo")
        );
        assert_eq!(native("/home/u/repo", false), PathBuf::from("/home/u/repo"));
    }

    #[test]
    fn the_top_folder_uses_this_platforms_separator() {
        // git prints `C:/Users/...` on Windows; joined with `\igris.toml` that read as a mixed path.
        let d = repo("toplevel-sep");
        let top = toplevel(&d).unwrap().join("igris.toml");
        let foreign = if cfg!(windows) { '/' } else { '\\' };
        assert!(
            !top.to_string_lossy().contains(foreign),
            "{}",
            top.display()
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_repository_with_no_commit_yet_takes_the_branch_it_is_on() {
        let d = repo("unborn");
        sh(&d, &["symbolic-ref", "HEAD", "refs/heads/trunk2"]);
        assert_eq!(default_branch(&d).as_deref(), Some("trunk2"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_remote_head_is_followed_even_when_a_local_branch_shares_its_short_name() {
        let d = repo("collide");
        fs::write(d.join("f"), "x").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        sh(&d, &["branch", "develop"]);
        // A local branch named `origin/develop` makes `--short` print `remotes/origin/develop`.
        sh(&d, &["branch", "origin/develop"]);
        sh(&d, &["update-ref", "refs/remotes/origin/develop", "HEAD"]);
        sh(
            &d,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/develop",
            ],
        );
        assert_eq!(default_branch(&d).as_deref(), Some("develop"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn the_current_branch_is_named_in_full_when_a_tag_shares_its_name() {
        let d = repo("tagged");
        fs::write(d.join("f"), "x").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        sh(&d, &["branch", "-m", "main", "release"]);
        // With a tag `release`, `--short` prints `heads/release`.
        sh(&d, &["tag", "release"]);
        assert_eq!(default_branch(&d).as_deref(), Some("release"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn work_hidden_from_git_status_still_counts_as_dirty() {
        let d = repo("hidden");
        fs::write(d.join("tracked.txt"), "x").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        assert!(!is_dirty(&d).unwrap());
        // An untracked file that `status.showUntrackedFiles=no` would hide.
        sh(&d, &["config", "status.showUntrackedFiles", "no"]);
        fs::write(d.join("new.txt"), "y").unwrap();
        assert!(is_dirty(&d).unwrap(), "{:?}", dirty_files(&d));
        fs::remove_file(d.join("new.txt")).unwrap();
        // A change that `--skip-worktree` or `--assume-unchanged` would hide.
        for flag in ["--skip-worktree", "--assume-unchanged"] {
            let undo = flag.replace("--", "--no-");
            sh(&d, &["update-index", flag, "tracked.txt"]);
            assert!(!is_dirty(&d).unwrap(), "{flag} on an unchanged file");
            fs::write(d.join("tracked.txt"), "changed").unwrap();
            assert!(is_dirty(&d).unwrap(), "{flag}: {:?}", dirty_files(&d));
            fs::write(d.join("tracked.txt"), "x").unwrap();
            sh(&d, &["update-index", undo.as_str(), "tracked.txt"]);
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_hidden_deletion_counts_as_dirty_but_a_sparse_exclusion_does_not() {
        let d = repo("hiddendel");
        fs::write(d.join("a.txt"), "x").unwrap();
        fs::write(d.join("b.txt"), "y").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        // A file git was told to ignore, then deleted.
        sh(&d, &["update-index", "--assume-unchanged", "a.txt"]);
        fs::remove_file(d.join("a.txt")).unwrap();
        assert!(is_dirty(&d).unwrap(), "{:?}", dirty_files(&d));
        sh(&d, &["update-index", "--no-assume-unchanged", "a.txt"]);
        sh(&d, &["checkout", "--", "a.txt"]);
        assert!(!is_dirty(&d).unwrap());
        // A sparse checkout leaves a file out on purpose.
        sh(&d, &["sparse-checkout", "set", "--no-cone", "/a.txt"]);
        assert!(!d.join("b.txt").exists());
        assert!(!is_dirty(&d).unwrap(), "{:?}", dirty_files(&d));
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn a_hidden_mode_or_type_change_counts_as_dirty() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let d = repo("hiddenmode");
        fs::write(d.join("run.sh"), "echo hi\n").unwrap();
        fs::write(d.join("data.txt"), "x").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        sh(&d, &["config", "core.filemode", "true"]);
        sh(
            &d,
            &["update-index", "--assume-unchanged", "run.sh", "data.txt"],
        );
        // Same content, new executable bit.
        fs::set_permissions(d.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_dirty(&d).unwrap(), "exec bit: {:?}", dirty_files(&d));
        fs::set_permissions(d.join("run.sh"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_dirty(&d).unwrap(), "{:?}", dirty_files(&d));
        // A file replaced by a link.
        fs::remove_file(d.join("data.txt")).unwrap();
        symlink("run.sh", d.join("data.txt")).unwrap();
        assert!(is_dirty(&d).unwrap(), "symlink: {:?}", dirty_files(&d));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_sparse_exclusion_that_is_also_assumed_unchanged_is_not_dirty() {
        let d = repo("sparse-both");
        fs::write(d.join("a.txt"), "x").unwrap();
        fs::write(d.join("b.txt"), "y").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        sh(&d, &["sparse-checkout", "set", "--no-cone", "/a.txt"]);
        sh(&d, &["update-index", "--assume-unchanged", "b.txt"]);
        assert!(!d.join("b.txt").exists());
        assert!(!is_dirty(&d).unwrap(), "{:?}", dirty_files(&d));
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_named_like_a_pathspec_is_still_checked() {
        let d = repo("magic");
        fs::write(d.join(":(literal)tracked"), "x").unwrap();
        fs::write(d.join("tracked"), "other").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        sh(
            &d,
            &["update-index", "--assume-unchanged", ":(literal)tracked"],
        );
        assert!(!is_dirty(&d).unwrap(), "{:?}", dirty_files(&d));
        fs::write(d.join(":(literal)tracked"), "changed").unwrap();
        assert!(is_dirty(&d).unwrap(), "{:?}", dirty_files(&d));
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn a_checkout_without_symlink_support_is_not_dirty() {
        use std::os::unix::fs::symlink;
        let d = repo("nosymlinks");
        symlink("target.txt", d.join("link")).unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        // With core.symlinks=false git writes the link as a plain file holding the target.
        sh(&d, &["config", "core.symlinks", "false"]);
        fs::remove_file(d.join("link")).unwrap();
        fs::write(d.join("link"), "target.txt").unwrap();
        sh(&d, &["update-index", "--assume-unchanged", "link"]);
        assert!(!is_dirty(&d).unwrap(), "{:?}", dirty_files(&d));
        fs::write(d.join("link"), "elsewhere").unwrap();
        assert!(is_dirty(&d).unwrap(), "{:?}", dirty_files(&d));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn the_current_branch_is_its_own_name_even_when_a_tag_shares_it() {
        let d = repo("curtag");
        fs::write(d.join("f"), "x").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        sh(&d, &["tag", "main"]);
        assert_eq!(current_branch(&d).unwrap(), "main");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_dangling_remote_head_is_not_followed() {
        let d = repo("dangling");
        fs::write(d.join("f"), "x").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        sh(&d, &["branch", "-M", "main"]);
        sh(&d, &["branch", "master"]);
        // origin/HEAD names origin/master, which does not exist.
        sh(
            &d,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/master",
            ],
        );
        assert_eq!(default_branch(&d).as_deref(), Some("main"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn igris_own_backup_of_the_config_does_not_make_the_repo_dirty() {
        let d = repo("bak");
        fs::write(d.join("igris.toml"), "[checks]\ncommand = \"true\"\n").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        fs::write(d.join("igris.toml.bak"), "old").unwrap();
        fs::write(d.join("igris.toml.bak.1"), "older").unwrap();
        assert!(!is_dirty(&d).unwrap(), "{:?}", dirty_files(&d));
        // Anything else still counts: another file, or the config itself changed.
        fs::write(d.join("notes.txt"), "x").unwrap();
        assert!(is_dirty(&d).unwrap());
        fs::remove_file(d.join("notes.txt")).unwrap();
        fs::write(d.join("igris.toml"), "changed").unwrap();
        assert!(is_dirty(&d).unwrap());
        let _ = fs::remove_dir_all(&d);
    }

    fn repo(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("igris-git-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        sh(&d, &["init", "-q", "-b", "main"]);
        d
    }

    #[test]
    fn a_rename_reports_both_paths_so_a_risky_source_is_not_hidden() {
        let d = repo("rename");
        fs::create_dir_all(d.join("src/auth")).unwrap();
        fs::write(d.join("src/auth/login.rs"), "fn login() {}\n".repeat(20)).unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        fs::create_dir_all(d.join("src/account")).unwrap();
        sh(&d, &["mv", "src/auth/login.rs", "src/account/login.rs"]);
        sh(&d, &["commit", "-q", "-m", "move"]);
        let files = changed_files(&d, "HEAD~1").unwrap();
        assert!(
            files.contains(&"src/auth/login.rs".to_string()),
            "{files:?}"
        );
        assert!(
            files.contains(&"src/account/login.rs".to_string()),
            "{files:?}"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn an_unusual_file_name_is_returned_as_it_is_not_quoted() {
        let d = repo("quote");
        fs::write(d.join("a.txt"), "x").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        fs::create_dir_all(d.join(".github/workflows")).unwrap();
        fs::write(d.join(".github/workflows/a\tb é.yml"), "on: push").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "ci"]);
        let files = changed_files(&d, "HEAD~1").unwrap();
        assert_eq!(files, [".github/workflows/a\tb é.yml"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn only_committed_work_counts_as_changed() {
        let d = repo("committed");
        fs::write(d.join("a.txt"), "x").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "base"]);
        let base = run(&d, &["rev-parse", "HEAD"]).unwrap().trim().to_string();
        fs::write(d.join("b.txt"), "y").unwrap();
        sh(&d, &["add", "."]);
        sh(&d, &["commit", "-q", "-m", "work"]);
        // A tracked edit nobody committed is not what would land.
        fs::write(d.join("a.txt"), "edited").unwrap();
        assert_eq!(changed_files(&d, &base).unwrap(), ["b.txt"]);
        let _ = fs::remove_dir_all(&d);
    }
}
