//! `igris doctor`: is this machine ready to run a task? Each check names its fix.

use crate::{Out, Refused, herdr_of};
use igris_core::config::Config;
use igris_core::git;
use igris_core::herdr::Herdr;
use serde_json::json;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Check {
    pub(crate) id: &'static str,
    pub(crate) ok: bool,
    pub(crate) detail: String,
    pub(crate) fix: String,
}

fn ok(id: &'static str, detail: impl Into<String>) -> Check {
    Check {
        id,
        ok: true,
        detail: detail.into(),
        fix: String::new(),
    }
}

fn fail(id: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        id,
        ok: false,
        detail: detail.into(),
        fix: fix.into(),
    }
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

pub(crate) fn which(name: &str) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH")?).collect();
    which_in(&dirs, name)
}

fn which_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    if cfg!(windows) {
        // The file Windows starts, never the extensionless shell script npm puts beside it.
        let pathext = std::env::var("PATHEXT").ok();
        let p = igris_core::platform::program(
            igris_core::platform::Os::Windows,
            name,
            dirs,
            pathext.as_deref(),
            Path::is_file,
        );
        // `program` hands the bare name back when nothing matched; a relative PATH entry still counts.
        return (p != Path::new(name) && p.is_file()).then_some(p);
    }
    let names = igris_core::platform::executable_names_here(name);
    dirs.iter()
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .find(|p| is_executable(p))
}

pub(crate) fn checks(repo: &Path, config: Option<&Path>) -> Vec<Check> {
    checks_with(repo, config, herdr_of)
}

/// The same checks for the terminal app, which starts only the `herdr` on PATH.
pub(crate) fn app_checks(repo: &Path) -> Vec<Check> {
    checks_with(repo, None, |c| Ok(crate::app_herdr_of(c)))
}

fn checks_with(
    repo: &Path,
    config: Option<&Path>,
    herdr_for: fn(&Config) -> Result<Herdr, Refused>,
) -> Vec<Check> {
    let top = git::toplevel(repo);
    let root = top.clone().unwrap_or_else(|_| repo.to_path_buf());
    let cfg = Config::load(&root, config);
    let mut out = vec![];

    out.push(match &cfg {
        Ok(c) => ok(
            "config",
            format!(
                "builder {}, reviewer {}, check `{}`",
                c.agents.builder, c.agents.reviewer, c.checks.command
            ),
        ),
        Err(e) => fail(
            "config",
            e.to_string(),
            "run `igris` to set it up, or see igris.example.toml at github.com/JlassiRafet/IGris",
        ),
    });

    let herdr = cfg.as_ref().map_or_else(|_| Ok(Herdr::local()), herdr_for);
    out.push(match herdr {
        Err(r) => fail("herdr", r.what, r.fix),
        Ok(herdr) => match herdr.call(&["agent", "list"]) {
            Ok(v) => ok(
                "herdr",
                format!(
                    "answering ({} agents running)",
                    v["agents"].as_array().map_or(0, Vec::len)
                ),
            ),
            Err(e) => fail("herdr", e.to_string(), e.hint),
        },
    });

    for (id, kind) in [
        ("builder", cfg.as_ref().map(|c| c.agents.builder.clone())),
        ("reviewer", cfg.as_ref().map(|c| c.agents.reviewer.clone())),
    ] {
        out.push(match kind {
            Err(_) => fail(
                id,
                "not checked: the config is not valid",
                "fix the config first",
            ),
            Ok(k) => match which(igris_core::config::executable(&k)) {
                Some(p) => ok(id, format!("{k} at {}", p.display())),
                None => fail(
                    id,
                    format!("'{}' is not on PATH", igris_core::config::executable(&k)),
                    format!("install {k} and log in with your subscription or key."),
                ),
            },
        });
    }

    out.push(match &top {
        Ok(t) => ok("repo", t.display().to_string()),
        Err(_) => fail(
            "repo",
            format!("{} is not a git repository", repo.display()),
            "run igris inside a git repository, or pass --repo",
        ),
    });
    out.push(match &top {
        Err(_) => fail("clean", "not checked: no repository", "see the repo check"),
        Ok(t) => match git::is_dirty(t) {
            Ok(false) => ok("clean", "no uncommitted changes"),
            Ok(true) => fail(
                "clean",
                "the repo has uncommitted changes",
                "commit or stash them: IGRIS branches from the committed base",
            ),
            Err(e) => fail("clean", e, "check that git works in this folder"),
        },
    });
    out.push(match (&top, &cfg) {
        (Ok(t), Ok(c)) if git::has_branch(t, &c.policy.base) => {
            ok("base", format!("branch {} exists", c.policy.base))
        }
        (Ok(_), Ok(c)) => fail(
            "base",
            format!("branch '{}' does not exist", c.policy.base),
            "create it, or set policy.base in igris.toml",
        ),
        _ => fail(
            "base",
            "not checked: needs a repository and a valid config",
            "see the checks above",
        ),
    });
    out.push(match &top {
        Err(_) => fail(
            "identity",
            "not checked: no repository",
            "see the repo check",
        ),
        // A commit needs both; `user.useConfigOnly` can leave one without the other.
        Ok(t) => identity(
            git::run(t, &["var", "GIT_AUTHOR_IDENT"])
                .and_then(|_| git::run(t, &["var", "GIT_COMMITTER_IDENT"])),
        ),
    });
    out
}

/// The builder commits its work, so git must know a name and email; without them every task stops
/// at the commit. The address is not shown: doctor output ends up in issues.
fn identity(ident: Result<String, String>) -> Check {
    match ident {
        Ok(_) => ok("identity", "git has a name and email for commits"),
        Err(_) => fail(
            "identity",
            "git has no user.name or user.email, so the builder cannot commit",
            // `;` works in sh and in both PowerShells; `&&` does not in Windows PowerShell 5.1.
            "git config --global user.name \"Name\"; git config --global user.email \"you@mail.com\"",
        ),
    }
}

pub fn run(repo: &Path, config: Option<&Path>, detect: bool) -> Out {
    let list = checks(repo, config);
    for c in &list {
        if c.ok {
            say!("ok    {:<9} {}", c.id, c.detail);
        } else {
            say!("fail  {:<9} {} -> {}", c.id, c.detail, c.fix);
        }
    }
    let all = list.iter().all(|c| c.ok);
    let mut v = json!({
        "ok": all,
        "checks": list.iter().map(|c| json!({"id": c.id, "ok": c.ok, "detail": c.detail, "fix": c.fix})).collect::<Vec<_>>(),
    });
    if detect {
        // The snapshot sits beside `ok` and `checks`, and is printed even when a check fails:
        // a script or an assistant needs to see the machine before there is a config.
        let snapshot = serde_json::to_value(igris_detect::detect(&igris_detect::RealHost::new()))?;
        v.as_object_mut()
            .expect("an object")
            .extend(snapshot.as_object().cloned().expect("an object"));
    }
    Ok((v, if all { 0 } else { 1 }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_git_identity_fails_with_the_commands_that_set_it() {
        let c = identity(Err("Author identity unknown".into()));
        assert!(!c.ok);
        // The test screen draws a fix in 85 columns.
        assert!(c.fix.chars().count() <= 85, "{}", c.fix);
        // Two whole commands, so either can be copied as it stands.
        assert!(
            c.fix.contains("git config --global user.name ")
                && c.fix.contains("git config --global user.email "),
            "{}",
            c.fix
        );
        let c = identity(Ok("Ada <ada@example.com> 1796405598 +0100\n".into()));
        assert!(c.ok);
        // Doctor output is pasted into public issues: it never shows the address.
        assert!(!c.detail.contains("ada@example.com"), "{}", c.detail);
    }

    #[cfg(windows)]
    #[test]
    fn on_windows_an_agent_is_shown_by_the_file_that_runs() {
        // npm puts `claude` (a shell script Windows cannot start) beside `claude.cmd`.
        let d = igris_core::testdir::make("doctor-which");
        std::fs::write(d.join("claude"), "#!/bin/sh").unwrap();
        std::fs::write(d.join("claude.cmd"), "@echo off").unwrap();
        assert_eq!(
            which_in(std::slice::from_ref(&d), "claude"),
            Some(d.join("claude.cmd"))
        );
        assert_eq!(which_in(&[d], "nope"), None);
    }
}
