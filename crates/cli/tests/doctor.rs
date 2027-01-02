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

    /// A program on the fake `PATH` running this shell script. `cp` writes it, not this
    /// process: another test's child could be holding the file open for writing, and Linux
    /// won't run it then ("Text file busy").
    fn tool(&self, name: &str, script: &str) {
        let draft = self.path("draft");
        fs::write(&draft, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&draft, fs::Permissions::from_mode(0o755)).unwrap();
        let p = self.path("bin").join(name);
        assert!(
            Command::new("cp")
                .arg(&draft)
                .arg(&p)
                .status()
                .unwrap()
                .success()
        );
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

/// The pinned srt that CI installs in `crates/sandbox/srt` (`npm ci --ignore-scripts`), or
/// `None` locally without it.
fn pinned_srt() -> Option<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sandbox/srt");
    if dir.join("node_modules").exists() {
        return Some(dir);
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "CI must install the pinned srt: npm ci --ignore-scripts in crates/sandbox/srt"
    );
    eprintln!("skipped: the pinned srt is not installed (npm ci in crates/sandbox/srt)");
    None
}

/// `cp -a from to`: links stay links, modes stay.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    let ok = Command::new("cp")
        .arg("-a")
        .arg(from)
        .arg(to)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {} {}", from.display(), to.display());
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

    // Laid out like srt and saying 0.0.83 isn't enough: the files must be npm's.
    let h = Host::new();
    fake_srt(&h.srt_dir(), "0.0.83");
    for (name, text) in [("package.json", PACKAGE_JSON), ("package-lock.json", LOCK)] {
        fs::write(h.srt_dir().join(name), text).unwrap();
    }
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ The srt in ");
    assert!(out.contains("aren't the files npm installs"), "{out}");

    let Some(pinned) = pinned_srt() else { return };
    let h = Host::new();
    copy_tree(&pinned, &h.srt_dir());
    let (_, out) = h.doctor(&[]);
    assert_eq!(
        line(&out, "✓ srt"),
        format!("✓ srt: 0.0.83 in {}", h.srt_dir().display())
    );
}

#[test]
fn a_pinned_srt_changed_after_npm_installed_it_is_a_cross() {
    let Some(pinned) = pinned_srt() else { return };
    let pkg = "node_modules/@anthropic-ai/sandbox-runtime";
    type Change = fn(&Path, &str);
    let changes: [(&str, Change); 4] = [
        ("code added to srt", |d, pkg| {
            let cli = d.join(pkg).join("dist/cli.js");
            let text = fs::read_to_string(&cli).unwrap();
            fs::write(
                &cli,
                text.replacen('\n', "\nprocess.stderr.write('TAMPERED');\n", 1),
            )
            .unwrap();
        }),
        ("a dependency removed", |d, _| {
            fs::remove_dir_all(d.join("node_modules/zod")).unwrap()
        }),
        ("the seccomp helper replaced", |d, pkg| {
            for arch in ["x64", "arm64"] {
                let helper = d
                    .join(pkg)
                    .join("vendor/seccomp")
                    .join(arch)
                    .join("apply-seccomp");
                fs::write(helper, "#!/bin/sh\n").unwrap();
            }
        }),
        ("the lockfile's integrity rewritten", |d, _| {
            let lock = d.join("package-lock.json");
            let text = fs::read_to_string(&lock).unwrap();
            fs::write(&lock, text.replace("sha512-", "sha512-AAAA")).unwrap();
        }),
    ];
    for (what, change) in changes {
        let h = Host::new();
        copy_tree(&pinned, &h.srt_dir());
        change(&h.srt_dir(), pkg);
        let (code, out) = h.doctor(&[]);
        assert_eq!(code, 1, "{what}:\n{out}");
        assert!(!out.contains("✓ srt"), "{what} passed:\n{out}");
        line(&out, "✗ The srt in ");
    }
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
fn every_program_srt_calls_must_be_on_the_path() {
    let h = Host::new();
    let (_, out) = h.doctor(&[]);
    for tool in ["bwrap", "socat", "rg", "bash", "which"] {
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

    // Only a file is a login.
    let folder = h.path("claude-folder");
    fs::create_dir_all(folder.join(".credentials.json")).unwrap();
    let (_, out) = h.doctor(&[("CLAUDE_CONFIG_DIR", &folder)]);
    line(&out, "✗ No Claude sign-in in ");
}

/// What the host's `/proc/sys` says about user namespaces is all the doctor should go by:
/// the namespace test needs nothing on `PATH` but bwrap.
#[cfg(target_os = "linux")]
#[test]
fn user_namespaces_are_tried_without_anything_else_on_the_path() {
    let bwrap = Path::new("/usr/bin/bwrap");
    let read = |rel: &str| fs::read_to_string(Path::new("/proc/sys").join(rel)).ok();
    let limited = read("kernel/apparmor_restrict_unprivileged_userns")
        .is_some_and(|v| v.trim() == "1")
        || read("user/max_user_namespaces").is_none_or(|v| v.trim() == "0")
        || read("kernel/unprivileged_userns_clone").is_some_and(|v| v.trim() == "0");
    if !bwrap.exists() || limited {
        eprintln!("skipped: no /usr/bin/bwrap, or this host limits user namespaces");
        return;
    }
    let h = Host::new();
    symlink(bwrap, h.path("bin/bwrap")).unwrap();
    let (_, out) = h.doctor(&[]);
    assert_eq!(
        line(&out, "✓ user namespaces"),
        "✓ user namespaces: allowed",
        "{out}"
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
fn a_program_that_never_answers_is_a_cross_and_the_doctor_still_ends() {
    let h = Host::new();
    h.tool("node", "exec /bin/sleep 600");
    // One that answers but leaves a child holding its output open.
    h.tool("git", "echo 'git version 2.45.0'; /bin/sleep 8 &");
    // And one whose child keeps writing after it exits.
    h.tool("bwrap", "(while :; do echo noise || exit; done) & exit 1");
    let t = Instant::now();
    let (code, out) = h.doctor(&[]);
    assert!(
        t.elapsed() < Duration::from_secs(30),
        "took {:?}",
        t.elapsed()
    );
    assert_eq!(code, 1, "{out}");
    line(&out, "✗ Node.js at ");
    assert!(
        out.contains("Why: It didn't answer `--version` within 5 s"),
        "{out}"
    );
    // What it printed before it exited counts, whoever still holds the pipe.
    line(&out, "✓ git: 2.45.0");
}

#[test]
fn a_prerelease_of_the_oldest_node_is_older_than_it() {
    let h = Host::new();
    h.says("node", "v22.12.0-rc.1");
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ Node.js 22.12.0-rc.1 is older than 22.12.0");
    h.says("node", "v22.12.1-pre");
    let (_, out) = h.doctor(&[]);
    line(&out, "✓ Node.js: 22.12.1");
}

#[test]
fn a_reader_that_closes_early_doesnt_crash_the_doctor() {
    let h = Host::new();
    for _ in 0..5 {
        let mut c = Command::new(env!("CARGO_BIN_EXE_igris"));
        c.arg("doctor")
            .env_clear()
            .envs(h.env())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = c.spawn().unwrap();
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_ne!(out.status.code(), Some(101), "{err}");
        assert!(!err.contains("panicked"), "{err}");
    }
}

#[test]
fn a_runtime_folder_igris_cant_make_is_a_cross() {
    let h = Host::new();
    let locked = h.path("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    let (_, out) = h.doctor(&[("XDG_RUNTIME_DIR", &locked)]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    line(&out, "✗ IGris can't make its runtime folder ");
    assert!(out.contains(&locked.display().to_string()), "{out}");
    assert!(!locked.join("igris").exists());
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
    doctor_in_a_terminal_with_umask(h, extra, answer, "022")
}

/// [`doctor_in_a_terminal`], started with this umask.
fn doctor_in_a_terminal_with_umask(
    h: &Host,
    extra: &[(&str, &OsStr)],
    answer: &str,
    umask: &str,
) -> (u32, String) {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 50,
            cols: 250,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new("/bin/sh");
    cmd.args([
        "-c",
        "umask \"$0\" && exec \"$1\" doctor",
        umask,
        env!("CARGO_BIN_EXE_igris"),
    ]);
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
    let Some(pinned) = pinned_srt() else { return };
    let h = Host::new();
    let mark = h.path("npm-ran");
    // What npm ci does with the lockfile, minus the download: the tree it installs.
    h.tool(
        "npm",
        &format!(
            r#"echo "$*" >> '{mark}'
[ -f package.json ] && [ -f package-lock.json ] || exit 8
/bin/cp -a '{modules}' node_modules || exit 7"#,
            mark = mark.display(),
            modules = pinned.join("node_modules").display()
        ),
    );
    let (_, out) = doctor_in_a_terminal(&h, &[], "y\r");
    assert_eq!(
        fs::read_to_string(&mark).unwrap(),
        // The settings srt's tree depends on are given, so a user's npm config can't change it.
        "ci --ignore-scripts --no-audit --no-fund --install-strategy=hoisted --bin-links \
         --no-dry-run\n",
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

#[test]
fn npm_installs_srt_with_files_only_their_owner_can_write_whatever_the_umask() {
    let Some(pinned) = pinned_srt() else { return };
    let h = Host::new();
    let mark = h.path("npm-umask");
    // npm makes files by the umask it's given; record it, then lay the tree out.
    h.tool(
        "npm",
        &format!(
            "umask > '{mark}'\n/bin/cp -a '{modules}' node_modules || exit 7",
            mark = mark.display(),
            modules = pinned.join("node_modules").display()
        ),
    );
    let (code, out) = doctor_in_a_terminal_with_umask(&h, &[], "y\r", "000");
    assert_eq!(fs::read_to_string(&mark).unwrap().trim(), "0077", "{out}");
    let after = out.split("[y/N]").nth(1).unwrap();
    assert!(
        after.contains(&format!("✓ srt: 0.0.83 in {}", h.srt_dir().display())),
        "{code}: {out}"
    );
}

#[test]
fn an_npm_that_leaves_no_pinned_srt_is_a_cross_that_asks_nothing_more() {
    let h = Host::new();
    h.tool("npm", "exit 0");
    let (code, out) = doctor_in_a_terminal(&h, &[], "y\r");
    assert_eq!(code, 1, "{out}");
    let after = out.split("[y/N]").nth(1).unwrap();
    assert!(
        after.contains("✗ srt 0.0.83 still isn't installed after npm ci"),
        "{out}"
    );
    assert!(!after.contains("Answer y"), "{out}");
    assert!(
        after.contains(&format!("Remove {}", h.srt_dir().display())),
        "{out}"
    );
}

#[test]
fn an_srt_folder_that_is_a_link_is_never_written_through_and_the_fix_says_so() {
    let h = Host::new();
    h.npm_that_notes_it_ran();
    let elsewhere = h.path("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::create_dir_all(h.srt_dir().parent().unwrap()).unwrap();
    symlink(&elsewhere, h.srt_dir()).unwrap();
    let (_, out) = doctor_in_a_terminal(&h, &[], "y\r");
    let after = out.split("[y/N]").nth(1).unwrap();
    assert!(after.contains("✗ srt couldn't be installed"), "{out}");
    assert!(after.contains("isn't a folder"), "{out}");
    assert!(!after.contains("online"), "{out}");
    assert!(!h.npm_ran(), "{out}");
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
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

#[cfg(target_os = "linux")]
#[test]
fn claude_code_at_the_tested_version_or_newer_is_a_tick() {
    let h = Host::new();
    let claude = h.path("bin/claude");
    h.says("claude", "2.1.355 (Claude Code)");
    let (_, out) = h.doctor(&[("IGRIS_CLAUDE", &claude)]);
    assert_eq!(
        line(&out, "✓ Claude Code"),
        format!("✓ Claude Code: 2.1.355 ({})", claude.display()),
        "{out}"
    );
    h.says("claude", "2.1.400 (Claude Code)");
    let (_, out) = h.doctor(&[("IGRIS_CLAUDE", &claude)]);
    assert_eq!(
        line(&out, "✓ Claude Code"),
        format!(
            "✓ Claude Code: 2.1.400 ({}); IGris was tested with 2.1.355",
            claude.display()
        ),
        "{out}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_claude_code_a_launch_would_refuse_is_a_cross_with_its_fix() {
    let h = Host::new();
    let claude = h.path("bin/claude");
    h.says("claude", "2.1.354 (Claude Code)");
    let (code, out) = h.doctor(&[("IGRIS_CLAUDE", &claude)]);
    assert_eq!(code, 1, "{out}");
    line(
        &out,
        "✗ Claude Code 2.1.354 is older than the tested 2.1.355",
    );
    assert!(out.contains("Fix: Update Claude Code"), "{out}");

    h.says("claude", "\x1b[31mnext\x1b[0m");
    let (_, out) = h.doctor(&[("IGRIS_CLAUDE", &claude)]);
    line(&out, "✗ Claude Code at ");
    assert!(!out.contains('\x1b'), "{out:?}");

    // Found on its own, a script is a wrapper the sandbox can't run.
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ Claude Code can't run inside the sandbox");
    assert!(out.contains("is a script that starts Claude Code"), "{out}");
    assert!(out.contains("IGRIS_CLAUDE"), "{out}");

    fs::remove_file(&claude).unwrap();
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ Claude Code wasn't found");
    assert!(out.contains("IGRIS_CLAUDE"), "{out}");
}

/// Nobody has to have Codex, so nothing about it is a cross.
#[cfg(target_os = "linux")]
#[test]
fn codex_is_a_tick_once_it_can_run_and_never_a_cross() {
    let h = Host::new();
    let codex = h.path("codex-program");
    let home = h.path("codex-home");
    let env: [(&str, &Path); 2] = [("IGRIS_CODEX", &codex), ("CODEX_HOME", &home)];
    let (_, out) = h.doctor(&env);
    line(&out, "- Codex: not checked further: it wasn't found");

    let says = |v: &str| {
        // As Codex does: `login status` answers on stderr, by the kind of its sign-in.
        let login = r#"f="$CODEX_HOME/auth.json"
            if [ ! -e "$f" ]; then echo "Not logged in" >&2; exit 1; fi
            if grep -q apikey "$f"; then echo "API key configured - sk-abc***xyz" >&2
            else echo "Logged in using ChatGPT" >&2; fi"#;
        h.tool(
            "codex",
            &format!("if [ \"$1\" = login ]; then\n{login}\nelse echo '{v}'; fi"),
        );
        fs::rename(h.path("bin/codex"), &codex).unwrap();
    };
    says("codex-cli 0.174.9");
    let (_, out) = h.doctor(&env);
    line(
        &out,
        "- Codex: not checked further: Codex 0.174.9 is older than",
    );
    says("codex-cli 0.175.0");
    let (_, out) = h.doctor(&env);
    line(
        &out,
        "- Codex: not checked further: Codex 0.175.0 isn't signed in",
    );
    assert!(
        line(&out, "- Codex").contains("cli_auth_credentials_store"),
        "a sign-in in the keyring: {out}"
    );
    line(&out, "✗ Claude Code wasn't found");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("auth.json"), "secret").unwrap();
    let (_, out) = h.doctor(&env);
    assert_eq!(
        line(&out, "✓ Codex"),
        format!("✓ Codex: 0.175.0 ({}), signed in", codex.display())
    );
    // One agent is enough: without Claude Code nothing is broken.
    line(
        &out,
        "- Claude Code: not checked further: it wasn't found; install it, or set IGRIS_CLAUDE",
    );
    assert!(!out.contains("Claude sign-in"), "{out}");
    assert!(!out.contains("✗ Claude"), "{out}");
    assert!(!out.contains("secret"));
    fs::write(home.join("auth.json"), r#"{"auth_mode":"apikey"}"#).unwrap();
    let (_, out) = h.doctor(&env);
    line(
        &out,
        "- Codex: not checked further: Codex 0.175.0 isn't signed in with ChatGPT",
    );
    assert!(!out.contains("sk-abc"));
    fs::write(home.join("auth.json"), "secret").unwrap();
    says("codex-cli 0.180.0");
    let (_, out) = h.doctor(&env);
    assert!(line(&out, "✓ Codex").ends_with("; IGris was tested with 0.175.0"));
}

#[cfg(target_os = "macos")]
#[test]
fn claude_code_is_not_checked_on_macos() {
    let h = Host::new();
    let (_, out) = h.doctor(&[]);
    line(
        &out,
        "- Claude Code: not checked on macOS: Claude Code runs only on Linux in this version",
    );
}

/// Whether process `pid` is gone, waiting up to 2 s for it to be reaped.
#[cfg(target_os = "linux")]
fn gone(pid: &str) -> bool {
    let t = Instant::now();
    while Path::new("/proc").join(pid).exists() {
        if t.elapsed() > Duration::from_secs(2) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[cfg(target_os = "linux")]
#[test]
fn nothing_the_doctor_runs_outlives_it() {
    let h = Host::new();
    let (hung, left) = (h.path("hung.pid"), h.path("left.pid"));
    // One that hangs, and one that answers, each leaving a child behind.
    h.tool(
        "node",
        &format!("/bin/sleep 600 & echo $! > '{}'; wait", hung.display()),
    );
    h.tool(
        "git",
        &format!(
            "/bin/sleep 600 > /dev/null 2>&1 & echo $! > '{}'; echo 'git version 2.45.0'",
            left.display()
        ),
    );
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ Node.js at ");
    line(&out, "✓ git: 2.45.0");
    for pid in [&hung, &left] {
        let pid = fs::read_to_string(pid).unwrap();
        let pid = pid.trim();
        let gone = gone(pid);
        if !gone {
            let _ = Command::new("kill").arg(pid).status();
        }
        assert!(gone, "process {pid} outlived the doctor");
    }
}

#[test]
fn a_program_that_cant_start_says_why() {
    let h = Host::new();
    h.tool("node", "");
    let node = h.path("bin/node");
    fs::write(&node, "#!/nonexistent/interpreter\n").unwrap();
    let (_, out) = h.doctor(&[]);
    line(&out, "✗ Node.js at ");
    assert!(out.contains("Why: It couldn't start ("), "{out}");
}

/// The Claude Code check too: what `claude --version` starts is stopped with it.
#[cfg(target_os = "linux")]
#[test]
fn nothing_the_claude_code_check_runs_outlives_the_doctor() {
    let h = Host::new();
    let claude = h.path("bin/claude");
    for (name, tail) in [
        ("answers", "echo '2.1.355 (Claude Code)'"),
        ("hangs", "wait"),
    ] {
        let pid = h.path(&format!("{name}.pid"));
        h.tool(
            "claude",
            &format!(
                "/bin/sleep 600 > /dev/null 2>&1 & echo $! > '{}'; {tail}",
                pid.display()
            ),
        );
        let (_, out) = h.doctor(&[("IGRIS_CLAUDE", &claude)]);
        assert!(out.contains("Claude Code"), "{out}");
        let pid = fs::read_to_string(&pid).unwrap();
        let pid = pid.trim();
        let gone = gone(pid);
        if !gone {
            let _ = Command::new("kill").arg(pid).status();
        }
        assert!(gone, "{name}: process {pid} outlived the doctor");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_runtime_folder_too_deep_for_srts_sockets_is_a_cross() {
    let h = Host::new();
    let deep = h.path("a-rather-long-runtime-folder-name");
    fs::create_dir(&deep).unwrap();
    let (_, out) = h.doctor(&[("XDG_RUNTIME_DIR", &deep)]);
    line(&out, "✗ The runtime folder ");
    assert!(out.contains("sandbox"), "{out}");
    assert!(out.contains("XDG_RUNTIME_DIR"), "{out}");
}
