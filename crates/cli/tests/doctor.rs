//! `igris doctor` against a controlled host: `PATH`, `HOME`, the data and runtime folders and
//! Claude's config folder point at a temp folder holding fake `node`, `git`, `bwrap` and `npm`
//! scripts that print chosen versions. Only what the doctor reads from `/proc/sys` stays the
//! real host's (the unit tests in `src/doctor.rs` and the sandbox crate cover that).

use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use tempfile::TempDir;

const LOCK: &str = include_str!("../../sandbox/srt/package-lock.json");
const PACKAGE_JSON: &str = include_str!("../../sandbox/srt/package.json");

struct Host {
    dir: TempDir,
}

impl Host {
    fn new() -> Host {
        let dir = tempfile::tempdir().unwrap();
        for d in ["bin", "home"] {
            fs::create_dir(dir.path().join(d)).unwrap();
        }
        Host { dir }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn srt_dir(&self) -> PathBuf {
        self.path("data/igris/srt")
    }

    /// A program on the fake `PATH` running this shell script.
    fn tool(&self, name: &str, script: &str) {
        let p = self.path("bin").join(name);
        fs::write(&p, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A program that prints `line` and exits 0.
    fn says(&self, name: &str, line: &str) {
        self.tool(name, &format!("echo '{line}'"));
    }

    /// An `npm` that only notes that it ran.
    fn npm_that_notes_it_ran(&self) {
        let mark = self.path("npm-ran");
        self.tool("npm", &format!("echo \"$*\" >> '{}'", mark.display()));
    }

    fn npm_ran(&self) -> bool {
        self.path("npm-ran").exists()
    }

    fn env(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("PATH", self.path("bin")),
            ("HOME", self.path("home")),
            ("XDG_DATA_HOME", self.path("data")),
            ("XDG_RUNTIME_DIR", self.path("run")),
        ]
    }

    /// `igris doctor` with only this host's environment (plus `extra`), not in a terminal.
    fn doctor(&self, extra: &[(&str, &Path)]) -> (i32, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_igris"));
        c.arg("doctor").env_clear().envs(self.env());
        for (k, v) in extra {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        (out.status.code().unwrap_or(-1), text)
    }
}

/// An srt package laid out as npm installs it, under `dir`.
fn fake_srt(dir: &Path, version: &str) {
    let pkg = dir.join("node_modules/@anthropic-ai/sandbox-runtime");
    fs::create_dir_all(pkg.join("dist")).unwrap();
    fs::write(
        pkg.join("package.json"),
        format!(r#"{{"name":"@anthropic-ai/sandbox-runtime","version":"{version}"}}"#),
    )
    .unwrap();
    fs::write(pkg.join("dist/cli.js"), "").unwrap();
    for arch in ["x64", "arm64"] {
        let d = pkg.join("vendor/seccomp").join(arch);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("apply-seccomp"), "").unwrap();
    }
    fs::create_dir_all(dir.join("node_modules/.bin")).unwrap();
    symlink(
        "../@anthropic-ai/sandbox-runtime/dist/cli.js",
        dir.join("node_modules/.bin/srt"),
    )
    .unwrap();
}

/// The line of the output that starts with `start`, or a panic showing the whole output.
fn line<'a>(out: &'a str, start: &str) -> &'a str {
    out.lines()
        .find(|l| l.starts_with(start))
        .unwrap_or_else(|| panic!("no line starting {start:?} in:\n{out}"))
}

#[test]
fn a_missing_srt_is_a_cross_and_outside_a_terminal_nothing_is_installed_or_created() {
    let h = Host::new();
    h.npm_that_notes_it_ran();
    let (code, out) = h.doctor(&[]);
    assert_eq!(code, 1, "{out}");
    line(&out, "✗ srt 0.0.83 isn't installed");
    assert!(
        out.contains("Run `igris doctor` in a terminal and answer y"),
        "{out}"
    );
    assert!(out.contains(&h.srt_dir().display().to_string()), "{out}");
    assert!(!h.npm_ran(), "npm ran without a yes");
    // A check reads; it never makes IGris's folders.
    assert!(
        !h.path("data").exists(),
        "the doctor created the data folder"
    );
    assert!(
        !h.path("run").exists(),
        "the doctor created the runtime folder"
    );
}

#[test]
fn an_srt_of_another_version_is_refused_and_the_pinned_one_passes() {
    let h = Host::new();
    fake_srt(&h.srt_dir(), "0.0.82");
    let (_, out) = h.doctor(&[]);
    let l = line(&out, "✗ The srt in ");
    assert!(l.contains("isn't the pinned 0.0.83"), "{out}");
    assert!(out.contains("0.0.82"), "{out}");

    let h = Host::new();
    fake_srt(&h.srt_dir(), "0.0.83");
    let (_, out) = h.doctor(&[]);
    assert_eq!(
        line(&out, "✓ srt"),
        format!("✓ srt: 0.0.83 in {}", h.srt_dir().display())
    );
}

#[test]
fn node_older_than_22_12_0_is_a_cross_and_22_12_0_passes() {
    let h = Host::new();
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ Node.js isn't installed");

    h.says("node", "v22.11.0");
    let (code, out) = h.doctor(&[]);
    assert_eq!(code, 1);
    line(&out, "✗ Node.js 22.11.0 is older than 22.12.0");

    h.says("node", "v22.12.0");
    let (_, out) = h.doctor(&[]);
    let node = h.path("bin/node");
    assert_eq!(
        line(&out, "✓ Node.js"),
        format!("✓ Node.js: 22.12.0 ({})", node.display())
    );
}

#[test]
fn git_older_than_2_38_is_a_cross_and_a_newer_one_passes() {
    let h = Host::new();
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ git isn't installed");

    h.says("git", "git version 2.37.9");
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ git 2.37.9 is older than 2.38.0");

    h.says("git", "git version 2.39.3 (Apple Git-145)");
    let (_, out) = h.doctor(&[]);
    line(&out, "✓ git: 2.39.3 (");
}

#[test]
fn a_program_that_prints_no_version_is_a_cross() {
    let h = Host::new();
    h.tool("node", "exit 3");
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ Node.js at ");
    assert!(out.contains("didn't report its version"), "{out}");
}

#[cfg(target_os = "linux")]
#[test]
fn bwrap_socat_and_rg_must_each_be_on_the_path() {
    let h = Host::new();
    let (_, out) = h.doctor(&[]);
    for tool in ["bwrap", "socat", "rg"] {
        line(&out, &format!("✗ {tool} isn't installed"));
    }
    h.says("bwrap", "bubblewrap 0.11.0");
    let (_, out) = h.doctor(&[]);
    assert_eq!(
        line(&out, "✓ bwrap"),
        format!("✓ bwrap: {}", h.path("bin/bwrap").display())
    );
    line(&out, "✗ socat isn't installed");
}

#[cfg(target_os = "linux")]
#[test]
fn a_missing_claude_sign_in_is_a_cross_naming_the_folder_checked() {
    let h = Host::new();
    let (_, out) = h.doctor(&[]);
    let default = h.path("home/.claude");
    let l = line(&out, "✗ No Claude sign-in in ");
    assert!(l.contains(&default.display().to_string()), "{out}");

    // `CLAUDE_CONFIG_DIR` wins; the file is only looked for, never opened (it's unreadable).
    let custom = h.path("claude-config");
    fs::create_dir(&custom).unwrap();
    let login = custom.join(".credentials.json");
    fs::write(&login, "").unwrap();
    fs::set_permissions(&login, fs::Permissions::from_mode(0o000)).unwrap();
    let (_, out) = h.doctor(&[("CLAUDE_CONFIG_DIR", &custom)]);
    assert_eq!(
        line(&out, "✓ Claude sign-in"),
        format!("✓ Claude sign-in: found in {}", custom.display())
    );
}

#[cfg(target_os = "macos")]
#[test]
fn claude_sign_in_is_not_checked_on_macos() {
    let h = Host::new();
    let (_, out) = h.doctor(&[]);
    let l = line(&out, "- Claude sign-in: not checked on macOS");
    assert!(
        l.contains(&h.path("home/.claude").display().to_string()),
        "{out}"
    );
}

#[test]
fn a_runtime_folder_that_isnt_a_folder_of_ours_is_a_cross() {
    let h = Host::new();
    let (_, out) = h.doctor(&[]);
    line(&out, "✓ runtime folder: ");

    fs::create_dir(h.path("run")).unwrap();
    fs::write(h.path("run/igris"), "").unwrap();
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ The runtime folder ");
    assert!(out.contains("isn't a folder owned by you"), "{out}");
}

#[test]
fn a_runtime_folder_too_deep_for_the_socket_is_a_cross() {
    let h = Host::new();
    let deep = h.path(&"d".repeat(120));
    let (_, out) = h.doctor(&[("XDG_RUNTIME_DIR", &deep)]);
    line(&out, "✗ The runtime folder ");
    assert!(out.contains("bytes; the limit is 103"), "{out}");
}

// ---- in a terminal ------------------------------------------------------------------------

/// `igris doctor` in a pseudo-terminal, with `extra` on top of the host's environment;
/// `answer` is typed once the question shows.
fn doctor_in_a_terminal(h: &Host, extra: &[(&str, &OsStr)], answer: &str) -> (u32, String) {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 50,
            cols: 250,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_igris"));
    cmd.arg("doctor");
    cmd.env_clear();
    for (k, v) in h.env() {
        cmd.env(k, v);
    }
    cmd.env("NO_COLOR", "1");
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let mut child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);
    let out = Arc::new(Mutex::new(Vec::new()));
    let mut reader = pair.master.try_clone_reader().unwrap();
    let sink = out.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            sink.lock().unwrap().extend_from_slice(&buf[..n]);
        }
    });
    let text = || String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
    let question = format!("Install srt 0.0.83 into {}? [y/N] ", h.srt_dir().display());
    let t = Instant::now();
    while !text().contains(&question) {
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "no question:\n{}",
            text()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut w = pair.master.take_writer().unwrap();
    w.write_all(answer.as_bytes()).unwrap();
    w.flush().unwrap();
    let t = Instant::now();
    let code = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s.exit_code();
        }
        // Long enough for the live test's real `npm ci`.
        assert!(t.elapsed() < Duration::from_secs(300), "igris didn't exit");
        std::thread::sleep(Duration::from_millis(20));
    };
    // The reader may still be draining the last lines.
    std::thread::sleep(Duration::from_millis(200));
    (code, text().replace("\r\n", "\n"))
}

#[test]
fn in_a_terminal_doctor_asks_and_a_no_installs_nothing() {
    let h = Host::new();
    h.npm_that_notes_it_ran();
    let (code, out) = doctor_in_a_terminal(&h, &[], "n\r");
    assert_eq!(code, 1, "{out}");
    assert!(!h.npm_ran(), "npm ran after a no:\n{out}");
    assert!(!h.path("data").exists(), "{out}");
}

#[test]
fn in_a_terminal_a_yes_installs_the_pinned_srt_with_npm_ci_and_checks_it_again() {
    let h = Host::new();
    let mark = h.path("npm-ran");
    // What npm ci does with the lockfile, minus the download: lay the package out.
    h.tool(
        "npm",
        &format!(
            r#"echo "$*" >> '{mark}'
[ -f package.json ] && [ -f package-lock.json ] || exit 8
p=node_modules/@anthropic-ai/sandbox-runtime
/bin/mkdir -p $p/dist $p/vendor/seccomp/x64 $p/vendor/seccomp/arm64 node_modules/.bin || exit 7
printf '{{"name":"@anthropic-ai/sandbox-runtime","version":"0.0.83"}}' > $p/package.json
: > $p/dist/cli.js
: > $p/vendor/seccomp/x64/apply-seccomp
: > $p/vendor/seccomp/arm64/apply-seccomp
/bin/ln -s ../@anthropic-ai/sandbox-runtime/dist/cli.js node_modules/.bin/srt"#,
            mark = mark.display()
        ),
    );
    let (_, out) = doctor_in_a_terminal(&h, &[], "y\r");
    assert_eq!(
        fs::read_to_string(&mark).unwrap(),
        "ci --ignore-scripts --no-audit --no-fund\n",
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(h.srt_dir().join("package-lock.json")).unwrap(),
        LOCK
    );
    assert_eq!(
        fs::read_to_string(h.srt_dir().join("package.json")).unwrap(),
        PACKAGE_JSON
    );
    let after = out.split("[y/N]").nth(1).unwrap();
    assert!(
        after.contains(&format!("✓ srt: 0.0.83 in {}", h.srt_dir().display())),
        "{out}"
    );
}

#[test]
fn a_failed_npm_is_a_cross_with_its_fix() {
    let h = Host::new();
    h.tool("npm", "exit 1");
    let (_, out) = doctor_in_a_terminal(&h, &[], "y\r");
    let after = out.split("[y/N]").nth(1).unwrap();
    assert!(after.contains("✗ srt couldn't be installed"), "{out}");
    assert!(after.contains("npm exited with"), "{out}");
}

/// The real `npm ci` from the network, into a temp data folder. By hand: `IGRIS_LIVE=1`.
#[test]
fn live_a_yes_installs_the_real_pinned_srt() {
    if std::env::var_os("IGRIS_LIVE").is_none() {
        eprintln!("skipped: set IGRIS_LIVE=1 to run npm ci for real");
        return;
    }
    let h = Host::new();
    // The real node and npm, as the user's own PATH finds them.
    let path = std::env::var_os("PATH").unwrap();
    let (_, out) = doctor_in_a_terminal(&h, &[("PATH", &path)], "y\r");
    let after = out.split("[y/N]").nth(1).unwrap();
    assert!(
        after.contains(&format!("✓ srt: 0.0.83 in {}", h.srt_dir().display())),
        "{out}"
    );
}
