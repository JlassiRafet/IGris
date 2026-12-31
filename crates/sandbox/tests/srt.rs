//! The srt wrapper: per-task settings (golden files per OS), the command it runs, and, with the
//! pinned srt installed (`npm ci --ignore-scripts` in `crates/sandbox/srt`), what a sandboxed
//! child can and can't do. CI must have srt installed; a local run without it skips those.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use igris_contracts::Secrets;
use igris_sandbox::paths::Root;
use igris_sandbox::srt::{self, Masked, Os, Policy, Srt};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use zeroize::Zeroizing;

const GRACE: Duration = Duration::from_millis(500);
const LIMIT: Duration = Duration::from_secs(90);

// ---- settings ----------------------------------------------------------------------------

fn sample(os: Os) -> Policy {
    Policy {
        os,
        worktree: "/repo/.igris/worktrees/t1".into(),
        home: "/data/igris/tasks/t1/home".into(),
        mailbox: "/run/igris/mailbox/t1".into(),
        srt_vendor: "/srt/vendor".into(),
        read: vec!["/opt/agent/bin/agent".into()],
        deny_write: vec!["/data/igris/tasks/t1/home/.agent/settings.json".into()],
        hosts: vec!["api.example.com".into()],
        path: vec![],
        masked: vec![Masked {
            name: "AGENT_API_KEY".into(),
            inject_hosts: vec!["api.example.com".into()],
        }],
    }
}

fn golden(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn linux_settings_match_the_golden_file() {
    assert_eq!(
        sample(Os::Linux).settings().unwrap(),
        golden("srt-linux.json")
    );
}

#[test]
fn macos_settings_match_their_own_golden_file() {
    assert_eq!(
        sample(Os::Macos).settings().unwrap(),
        golden("srt-macos.json")
    );
}

fn keys(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                out.insert(k.clone());
                keys(v, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| keys(v, out)),
        _ => {}
    }
}

/// Every srt switch that weakens the sandbox or lets a command reach the host around it.
const WEAKENING: &[&str] = &[
    "allowNestedUserNamespaces",
    "enableWeakerNestedSandbox",
    "enableWeakerNetworkIsolation",
    "allowAllUnixSockets",
    "allowUnixSockets",
    "allowAppleEvents",
    "allowMachLookup",
    "allowLocalBinding",
    "allowGitConfig",
    "allowPty",
    "disabled",
    "ignoreViolations",
    "parentProxy",
    "mitmProxy",
];

#[test]
fn no_setting_ever_weakens_the_sandbox() {
    for os in [Os::Linux, Os::Macos] {
        for masked in [false, true] {
            let mut p = sample(os);
            if !masked {
                p.masked.clear();
            }
            let s = p.settings().unwrap();
            let mut found = BTreeSet::new();
            keys(&s, &mut found);
            for k in WEAKENING {
                assert!(!found.contains(*k), "{os:?}: settings carry {k}");
            }
            assert_eq!(s["filesystem"]["denyRead"][0], "/", "{os:?}: not root-deny");
            assert_eq!(s["network"]["strictAllowlist"], true);
        }
    }
}

#[test]
fn tls_is_terminated_only_when_a_credential_is_masked() {
    let mut p = sample(Os::Linux);
    p.masked.clear();
    let s = p.settings().unwrap();
    assert!(s["network"].get("tlsTerminate").is_none());
    assert!(s.get("credentials").is_none());
}

#[test]
fn a_mask_must_name_exact_allowed_injection_hosts() {
    for hosts in [
        vec![],
        vec!["*.example.com".to_string()],
        vec!["other.example.com".to_string()],
        vec![String::new()],
    ] {
        let mut p = sample(Os::Linux);
        p.masked[0].inject_hosts = hosts.clone();
        assert!(p.settings().is_err(), "accepted inject hosts {hosts:?}");
    }
}

#[test]
fn no_read_rule_reaches_over_the_request_folder() {
    // srt 0.0.83 lands a parent's read rule over `req/` and makes it read-only.
    for extra in [
        "/run/igris/mailbox/t1",
        "/run/igris",
        "/run/igris/mailbox/t1/req",
    ] {
        let mut p = sample(Os::Linux);
        p.read.push(extra.into());
        assert!(p.settings().is_err(), "accepted a read rule for {extra}");
    }
}

#[test]
fn a_read_rule_is_resolved_before_the_request_folder_check() {
    // The verifier's case: `req/..` is the mailbox itself, and srt binds it over `req/`.
    for extra in [
        "/run/igris/mailbox/t1/req/..",
        "/run/igris/mailbox/t1/ans/..",
        "/run/igris/mailbox/t1/./req",
        "/run/igris/elsewhere/../mailbox/t1",
    ] {
        let mut p = sample(Os::Linux);
        p.read.push(extra.into());
        assert!(p.settings().is_err(), "accepted a read rule for {extra}");
    }
    // `..` that leads somewhere else is fine.
    let mut p = sample(Os::Linux);
    p.read.push("/run/igris/mailbox/t1/req/../../t2".into());
    assert!(p.settings().is_ok());
}

#[test]
fn a_link_to_the_mailbox_or_above_it_is_refused_as_a_read_rule() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("mb/req")).unwrap();
    fs::create_dir_all(root.join("other")).unwrap();
    symlink(root.join("mb"), root.join("to-mb")).unwrap();
    symlink(&root, root.join("to-root")).unwrap();
    symlink("../mb", root.join("other/relative-to-mb")).unwrap();
    symlink(root.join("other"), root.join("to-other")).unwrap();
    let policy = |mailbox: PathBuf, extra: PathBuf| {
        let mut p = sample(Os::Linux);
        p.mailbox = mailbox;
        p.read.push(extra);
        p
    };
    for extra in [
        root.join("to-mb"),
        root.join("to-root/mb"),
        root.join("to-mb/req/.."),
        root.join("other/relative-to-mb"),
    ] {
        let p = policy(root.join("mb"), extra.clone());
        assert!(p.settings().is_err(), "accepted {}", extra.display());
    }
    // The mailbox named through a link, the rule naming its real place.
    let p = policy(root.join("to-mb"), root.join("mb"));
    assert!(p.settings().is_err(), "accepted the mailbox's real path");
    // A link that leads elsewhere is fine.
    let p = policy(root.join("mb"), root.join("to-other"));
    assert!(p.settings().is_ok());
}

#[test]
fn lists_and_the_settings_file_stay_small() {
    let ok = |p: &Policy| p.settings().is_ok();
    let mut p = sample(Os::Linux);
    p.hosts = (0..srt::MAX_LIST)
        .map(|i| format!("h{i}.example.com"))
        .collect();
    p.masked[0].inject_hosts = vec!["h0.example.com".into()];
    assert!(ok(&p), "{} hosts are allowed", srt::MAX_LIST);
    p.hosts.push("one-more.example.com".into());
    assert!(!ok(&p));

    let mut p = sample(Os::Linux);
    p.read = (0..=srt::MAX_LIST)
        .map(|i| format!("/opt/r{i}").into())
        .collect();
    assert!(!ok(&p));
    let mut p = sample(Os::Linux);
    p.deny_write = (0..=srt::MAX_LIST)
        .map(|i| format!("/w/d{i}").into())
        .collect();
    assert!(!ok(&p));
    let mut p = sample(Os::Linux);
    p.masked[0].inject_hosts = vec!["api.example.com".into(); srt::MAX_LIST + 1];
    assert!(!ok(&p));

    // Few entries, but long ones: the file as a whole is capped too.
    let mut p = sample(Os::Macos);
    let long = "x".repeat(srt::MAX_SETTINGS / 40);
    p.read = (0..50).map(|i| format!("/opt/{i}/{long}").into()).collect();
    assert!(!ok(&p));
}

#[test]
fn settings_are_written_beneath_a_root() {
    let dir = tempfile::tempdir().unwrap();
    let p = sample(Os::Linux);
    let f = p
        .write_settings(&Root::open(dir.path()).unwrap(), "srt.json")
        .unwrap();
    assert_eq!(f, dir.path().join("srt.json"));
    let back: Value = serde_json::from_str(&fs::read_to_string(&f).unwrap()).unwrap();
    assert_eq!(back, p.settings().unwrap());
}

// ---- finding srt -------------------------------------------------------------------------

/// A package laid out like the npm one, whose `cli.js` prints its arguments and environment.
fn fake_package(name: &str, version: &str, seccomp: bool) -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let pkg = dir
        .path()
        .join("node_modules/@anthropic-ai/sandbox-runtime");
    fs::create_dir_all(pkg.join("dist")).unwrap();
    fs::write(
        pkg.join("package.json"),
        format!(r#"{{"name":"{name}","version":"{version}"}}"#),
    )
    .unwrap();
    let cli = pkg.join("dist/cli.js");
    fs::write(
        &cli,
        "#!/bin/sh\nfor a in \"$@\"; do printf 'arg %s\\n' \"$a\"; done\nenv | sed 's/^/env /'\n",
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
    if seccomp {
        for arch in ["x64", "arm64"] {
            let d = pkg.join("vendor/seccomp").join(arch);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("apply-seccomp"), "").unwrap();
        }
    }
    let bin = dir.path().join("node_modules/.bin");
    fs::create_dir_all(&bin).unwrap();
    symlink(
        "../@anthropic-ai/sandbox-runtime/dist/cli.js",
        bin.join("srt"),
    )
    .unwrap();
    (dir, bin.join("srt"))
}

#[test]
fn the_pinned_srt_is_found_through_its_bin_link() {
    let (dir, bin) = fake_package(srt::PACKAGE, srt::VERSION, true);
    let s = Srt::at(&bin).unwrap();
    let pkg = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("node_modules/@anthropic-ai/sandbox-runtime");
    assert_eq!(s.vendor(), pkg.join("vendor"));
}

#[test]
fn any_other_version_or_package_is_refused() {
    for (name, version) in [
        (srt::PACKAGE, "0.0.84"),
        (srt::PACKAGE, "latest"),
        ("sandbox-runtime", srt::VERSION),
    ] {
        let (_dir, bin) = fake_package(name, version, true);
        assert!(Srt::at(&bin).is_err(), "accepted {name}@{version}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn srt_without_its_seccomp_helper_is_refused() {
    // Without it srt only warns and runs with unix sockets unrestricted.
    let (_dir, bin) = fake_package(srt::PACKAGE, srt::VERSION, false);
    assert!(Srt::at(&bin).is_err());
}

// ---- the installed tree ------------------------------------------------------------------

/// A small tree laid out like `node_modules`: a folder, a plain file, an executable and a link.
fn small_tree() -> TempDir {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    fs::create_dir_all(root.join("pkg/dist")).unwrap();
    fs::create_dir(root.join(".bin")).unwrap();
    fs::write(root.join("pkg/package.json"), "{}").unwrap();
    fs::write(root.join("pkg/dist/cli.js"), "run()").unwrap();
    fs::set_permissions(
        root.join("pkg/dist/cli.js"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    symlink("../pkg/dist/cli.js", root.join(".bin/cli")).unwrap();
    fs::write(root.join(".package-lock.json"), "npm's own notes").unwrap();
    d
}

#[test]
fn every_change_to_an_installed_tree_changes_its_digest() {
    let base = srt::tree_sha256(small_tree().path()).unwrap();
    assert_eq!(base.len(), 64, "{base}");
    // The same tree built again gives the same digest.
    assert_eq!(srt::tree_sha256(small_tree().path()).unwrap(), base);
    // npm rewrites its own `.package-lock.json`; what runs is the rest.
    let d = small_tree();
    fs::write(d.path().join(".package-lock.json"), "other notes").unwrap();
    assert_eq!(srt::tree_sha256(d.path()).unwrap(), base);

    type Change = fn(&Path);
    let changes: [(&str, Change); 8] = [
        ("an edited file", |r| {
            fs::write(r.join("pkg/dist/cli.js"), "evil()").unwrap()
        }),
        ("a removed file", |r| {
            fs::remove_file(r.join("pkg/package.json")).unwrap()
        }),
        ("an added file", |r| {
            fs::write(r.join("pkg/extra.js"), "").unwrap()
        }),
        ("an added folder", |r| {
            fs::create_dir(r.join("pkg/extra")).unwrap()
        }),
        ("a lost executable bit", |r| {
            fs::set_permissions(r.join("pkg/dist/cli.js"), fs::Permissions::from_mode(0o644))
                .unwrap()
        }),
        ("a link to elsewhere", |r| {
            fs::remove_file(r.join(".bin/cli")).unwrap();
            symlink("/bin/sh", r.join(".bin/cli")).unwrap();
        }),
        ("a file swapped for a link", |r| {
            fs::remove_file(r.join("pkg/package.json")).unwrap();
            symlink("/etc/hostname", r.join("pkg/package.json")).unwrap();
        }),
        ("a renamed file", |r| {
            fs::rename(r.join("pkg/package.json"), r.join("pkg/package.jsom")).unwrap()
        }),
    ];
    for (what, change) in changes {
        let d = small_tree();
        change(d.path());
        assert_ne!(
            srt::tree_sha256(d.path()).unwrap(),
            base,
            "{what} kept the digest"
        );
    }
}

#[test]
fn a_tree_that_isnt_npms_or_has_a_special_file_is_refused() {
    let d = small_tree();
    nix::unistd::mkfifo(&d.path().join("pkg/pipe"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    assert!(srt::tree_sha256(d.path()).is_err());
    // A fake laid out like srt, of the pinned version, isn't the pinned srt.
    let (dir, _bin) = fake_package(srt::PACKAGE, srt::VERSION, true);
    for (name, text) in [
        ("package.json", srt::PACKAGE_JSON),
        ("package-lock.json", srt::PACKAGE_LOCK),
    ] {
        fs::write(dir.path().join(name), text).unwrap();
    }
    let e = srt::installed(dir.path()).unwrap_err();
    assert!(
        e.to_string().contains("aren't the files npm installs"),
        "{e}"
    );
}

/// After an upgrade that moves the pin, nobody touched the files: the message says so.
#[test]
fn an_srt_another_igris_version_installed_is_named_as_such() {
    let (dir, _bin) = fake_package(srt::PACKAGE, srt::VERSION, true);
    fs::write(dir.path().join("package.json"), srt::PACKAGE_JSON).unwrap();
    fs::write(dir.path().join("package-lock.json"), "an older lockfile").unwrap();
    let e = srt::installed(dir.path()).unwrap_err().to_string();
    assert!(e.contains("another version of IGris"), "{e}");
}

#[test]
fn the_pinned_srt_npm_installs_from_the_lockfile_is_the_tree_igris_knows() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("srt");
    if !dir.join("node_modules").exists() {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must install the pinned srt: npm ci --ignore-scripts in crates/sandbox/srt"
        );
        eprintln!("skipped: the pinned srt is not installed (npm ci in crates/sandbox/srt)");
        return;
    }
    let got = srt::tree_sha256(&dir.join("node_modules")).unwrap();
    assert_eq!(
        got,
        srt::TREE_SHA256,
        "npm ci --ignore-scripts from the pinned lockfile gives this tree; if the pin changed, \
         set TREE_SHA256 to it"
    );
    srt::installed(&dir).unwrap();
    // Its lockfile changed is refused even with the same files.
    let copy = tempfile::tempdir().unwrap();
    let ok = Command::new("cp")
        .arg("-a")
        .arg(dir.join("node_modules"))
        .arg(copy.path())
        .status()
        .unwrap()
        .success();
    assert!(ok);
    fs::write(copy.path().join("package.json"), srt::PACKAGE_JSON).unwrap();
    fs::write(
        copy.path().join("package-lock.json"),
        srt::PACKAGE_LOCK.replace("sha512-", "sha512-AAAA"),
    )
    .unwrap();
    let e = srt::installed(copy.path()).unwrap_err();
    assert!(e.to_string().contains("package-lock.json"), "{e}");
}

#[test]
fn a_pinned_srt_reached_through_a_link_or_writable_by_others_is_refused() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("srt");
    if !dir.join("node_modules").exists() {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must install the pinned srt: npm ci --ignore-scripts in crates/sandbox/srt"
        );
        eprintln!("skipped: the pinned srt is not installed (npm ci in crates/sandbox/srt)");
        return;
    }
    let base = tempfile::tempdir().unwrap();
    let good = base.path().join("good");
    let ok = Command::new("cp")
        .arg("-a")
        .arg(&dir)
        .arg(&good)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    srt::installed(&good).unwrap();

    // `srt` itself a link to a good copy.
    let linked = base.path().join("linked");
    symlink(&good, &linked).unwrap();
    let e = srt::installed(&linked).unwrap_err();
    assert!(e.to_string().contains("link"), "{e}");

    // Its node_modules a link to a good copy elsewhere.
    let outer = base.path().join("outer");
    fs::create_dir(&outer).unwrap();
    for name in ["package.json", "package-lock.json"] {
        fs::copy(good.join(name), outer.join(name)).unwrap();
    }
    symlink(good.join("node_modules"), outer.join("node_modules")).unwrap();
    let e = srt::installed(&outer).unwrap_err();
    assert!(e.to_string().contains("link"), "{e}");

    // A folder in it anyone can write to.
    let zod = good.join("node_modules/zod");
    fs::set_permissions(&zod, fs::Permissions::from_mode(0o777)).unwrap();
    let e = srt::installed(&good).unwrap_err();
    assert!(e.to_string().contains("others can write"), "{e}");
    fs::set_permissions(&zod, fs::Permissions::from_mode(0o755)).unwrap();
    srt::installed(&good).unwrap();

    // A pipe where a file should be is refused, never read (reading one would wait forever).
    for rel in ["package.json", "node_modules/zod/package.json"] {
        let file = good.join(rel);
        let kept = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        nix::unistd::mkfifo(&file, nix::sys::stat::Mode::S_IRWXU).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = good.clone();
        std::thread::spawn(move || tx.send(srt::installed(&dir).map(|_| ())));
        let got = rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("a pipe at {rel} held the check"));
        assert!(got.is_err(), "a pipe at {rel} passed");
        fs::remove_file(&file).unwrap();
        fs::write(&file, kept).unwrap();
    }
    srt::installed(&good).unwrap();

    // The same one level up: node_modules itself, and the srt folder.
    for d in [good.join("node_modules"), good.clone()] {
        fs::set_permissions(&d, fs::Permissions::from_mode(0o777)).unwrap();
        let e = srt::installed(&good).unwrap_err();
        assert!(
            e.to_string().contains("others can write"),
            "{}: {e}",
            d.display()
        );
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
    }
    srt::installed(&good).unwrap();
}

// ---- the command -------------------------------------------------------------------------

fn fake_task(os: Os, root: &Path) -> Policy {
    Policy {
        os,
        worktree: root.join("wt"),
        home: root.join("home"),
        mailbox: root.join("mb"),
        srt_vendor: root.join("vendor"),
        read: vec![],
        deny_write: vec![],
        hosts: vec!["api.example.com".into()],
        path: vec![],
        masked: vec![Masked {
            name: "AGENT_API_KEY".into(),
            inject_hosts: vec!["api.example.com".into()],
        }],
    }
}

fn secret(name: &str, value: &str) -> Secrets {
    Secrets(vec![(name.into(), Zeroizing::new(value.into()))])
}

#[tokio::test]
async fn srt_gets_a_cleared_environment_and_the_child_its_private_one() {
    let (dir, bin) = fake_package(srt::PACKAGE, srt::VERSION, true);
    let s = Srt::at(&bin).unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("wt")).unwrap();
    let p = fake_task(Os::current(), &root);
    let settings = root.join("srt.json");
    let args: Vec<OsString> = vec!["a b".into(), "c".into()];
    let mut g = s
        .spawn(
            &settings,
            &p,
            Path::new("/bin/prog"),
            &args,
            &secret("AGENT_API_KEY", "k-123"),
            GRACE,
        )
        .unwrap();
    let c = g.child();
    assert!(c.stdin.is_some() && c.stdout.is_some() && c.stderr.is_some());
    let mut out = String::new();
    c.stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .await
        .unwrap();
    assert!(g.wait(LIMIT).await.unwrap().unwrap().success());

    let args: Vec<&str> = out.lines().filter_map(|l| l.strip_prefix("arg ")).collect();
    let h = |rel: &str| format!("{}{rel}", p.home.display());
    // A Linux /etc/localtime that links into /usr is named by TZ (see the time-zone test).
    let localtime = Path::new("/etc/localtime");
    let tz = fs::canonicalize(localtime)
        .ok()
        .filter(|z| Os::current() == Os::Linux && localtime.is_symlink() && z.starts_with("/usr"))
        .map(|z| format!("TZ=:{}", z.display()));
    let mut expected = vec![
        "--settings".to_string(),
        settings.display().to_string(),
        "--".into(),
        "/usr/bin/env".into(),
        format!("HOME={}", h("")),
        format!("XDG_CONFIG_HOME={}", h("/.config")),
        format!("XDG_DATA_HOME={}", h("/.local/share")),
        format!("XDG_STATE_HOME={}", h("/.local/state")),
        format!("XDG_CACHE_HOME={}", h("/.cache")),
        format!("XDG_RUNTIME_DIR={}", h("/.run")),
        format!("TMPDIR={}", h("/tmp")),
        "PATH=/usr/bin:/bin".into(),
        format!("GIT_DIR={}", h("/.igris-git")),
        format!("GIT_WORK_TREE={}", p.worktree.display()),
    ];
    expected.extend(tz);
    expected.extend(["/bin/prog".into(), "a b".into(), "c".into()]);
    assert_eq!(args, expected);

    let env: Vec<&str> = out.lines().filter_map(|l| l.strip_prefix("env ")).collect();
    let names: BTreeSet<&str> = env.iter().map(|l| l.split('=').next().unwrap()).collect();
    let allowed: BTreeSet<&str> = [
        "AGENT_API_KEY",
        "HOME",
        "LANG",
        "PATH",
        "TERM",
        "TMPDIR",
        // added by the shell running the fake
        "PWD",
        "OLDPWD",
        "SHLVL",
        "_",
    ]
    .into();
    assert!(names.is_subset(&allowed), "srt saw {names:?}");
    assert!(env.contains(&format!("TMPDIR={}/srt-tmp", p.mailbox.display()).as_str()));
    assert!(env.contains(&format!("PWD={}", p.worktree.display()).as_str()));
}

#[test]
fn a_program_must_be_an_absolute_path_env_cannot_misread() {
    let (dir, bin) = fake_package(srt::PACKAGE, srt::VERSION, true);
    let s = Srt::at(&bin).unwrap();
    let p = fake_task(Os::current(), dir.path());
    for prog in ["prog", "./prog", "/bin/a=b"] {
        let r = s.spawn(
            &dir.path().join("srt.json"),
            &p,
            Path::new(prog),
            &[],
            &Secrets::default(),
            GRACE,
        );
        assert!(r.is_err(), "accepted program {prog}");
    }
}

#[test]
fn a_secret_that_srt_would_not_mask_is_refused() {
    let (dir, bin) = fake_package(srt::PACKAGE, srt::VERSION, true);
    let s = Srt::at(&bin).unwrap();
    let p = fake_task(Os::current(), dir.path());
    let r = s.spawn(
        &dir.path().join("srt.json"),
        &p,
        Path::new("/bin/prog"),
        &[],
        &secret("OTHER_TOKEN", "t"),
        GRACE,
    );
    assert!(r.is_err());
}

// ---- the task home -----------------------------------------------------------------------

#[test]
fn the_task_home_gets_private_xdg_folders() {
    let dir = tempfile::tempdir().unwrap();
    srt::prepare_home(&Root::open(dir.path()).unwrap()).unwrap();
    for d in [
        ".config",
        ".local/share",
        ".local/state",
        ".cache",
        ".run",
        "tmp",
    ] {
        let m = fs::symlink_metadata(dir.path().join(d)).unwrap();
        assert!(m.is_dir(), "{d}");
        assert_eq!(m.permissions().mode() & 0o777, 0o700, "{d}");
    }
}

#[test]
fn a_planted_link_in_the_task_home_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    symlink(elsewhere.path(), dir.path().join(".cache")).unwrap();
    assert!(srt::prepare_home(&Root::open(dir.path()).unwrap()).is_err());
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}

// ---- inside the real srt -----------------------------------------------------------------

fn installed() -> Option<Srt> {
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("srt/node_modules/.bin/srt");
    if !bin.exists() {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must install the pinned srt: npm ci --ignore-scripts in crates/sandbox/srt"
        );
        eprintln!("skipped: the pinned srt is not installed (npm ci in crates/sandbox/srt)");
        return None;
    }
    if userns_limited() {
        eprintln!(
            "skipped: AppArmor limits user namespaces here, so srt can't run (see the next test)"
        );
        return None;
    }
    Some(Srt::at(&bin).unwrap())
}

/// Ubuntu 24.04 and later: programs get user namespaces without capabilities, and srt's
/// seccomp helper needs a nested one with them.
fn userns_limited() -> bool {
    std::env::var_os("IGRIS_TEST_SANDBOX").is_none()
        && fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
            .is_ok_and(|v| v.trim() == "1")
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn under_apparmors_user_namespace_limit_srt_refuses_and_runs_nothing() {
    if !userns_limited() {
        eprintln!("skipped: no AppArmor user-namespace limit here");
        return;
    }
    let s = Srt::at(&Path::new(env!("CARGO_MANIFEST_DIR")).join("srt/node_modules/.bin/srt"))
        .expect("the pinned srt must be installed");
    let t = task(&s, &[], vec![]);
    let args: Vec<OsString> = vec!["-c".into(), "echo ran > ran".into()];
    let mut g = s
        .spawn(
            &t.settings,
            &t.policy,
            Path::new("/bin/bash"),
            &args,
            &Secrets::default(),
            GRACE,
        )
        .unwrap();
    let mut err = String::new();
    g.child()
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .await
        .unwrap();
    let status = g.wait(LIMIT).await.unwrap().unwrap();
    eprintln!("srt under the limit: {status}: {err}");
    assert!(!status.success(), "srt ran under the limit");
    assert!(!t.policy.worktree.join("ran").exists(), "the command ran");
}

struct Task {
    _dir: TempDir,
    root: PathBuf,
    policy: Policy,
    settings: PathBuf,
}

const CANARY: &str = "igris-canary-5f1c";

fn task(s: &Srt, hosts: &[&str], masked: Vec<Masked>) -> Task {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for d in ["wt", "home", "mb/req", "mb/ans", "mb/srt-tmp"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    fs::write(root.join("outside.txt"), CANARY).unwrap();
    srt::prepare_home(&Root::open(&root.join("home")).unwrap()).unwrap();
    let policy = Policy {
        os: Os::current(),
        worktree: root.join("wt"),
        home: root.join("home"),
        mailbox: root.join("mb"),
        srt_vendor: s.vendor(),
        read: vec![],
        deny_write: vec![],
        hosts: hosts.iter().map(|h| h.to_string()).collect(),
        path: vec![],
        masked,
    };
    let settings = policy
        .write_settings(&Root::open(&root).unwrap(), "srt.json")
        .unwrap();
    Task {
        _dir: dir,
        root,
        policy,
        settings,
    }
}

/// Runs `bash -c script _ <task root>` inside srt; returns stdout and stderr together.
async fn run(s: &Srt, t: &Task, script: &str, secrets: &Secrets) -> String {
    let args: Vec<OsString> = vec![
        "-c".into(),
        script.into(),
        "_".into(),
        t.root.clone().into(),
    ];
    let mut g = s
        .spawn(
            &t.settings,
            &t.policy,
            Path::new("/bin/bash"),
            &args,
            secrets,
            GRACE,
        )
        .unwrap();
    drop(g.child().stdin.take());
    let (mut o, mut e) = (
        g.child().stdout.take().unwrap(),
        g.child().stderr.take().unwrap(),
    );
    let (mut out, mut err) = (String::new(), String::new());
    let (a, b) = tokio::join!(o.read_to_string(&mut out), e.read_to_string(&mut err));
    a.unwrap();
    b.unwrap();
    let status = g.wait(LIMIT).await.unwrap().unwrap();
    assert!(status.success(), "srt failed: {status}\n{out}\n{err}");
    out + &err
}

/// srt takes `*`, `?` and `[…]` in a path as a pattern. IGris names folders, so such a folder
/// opens itself and never the ones a pattern would match.
#[tokio::test]
async fn a_folder_named_like_a_pattern_opens_only_itself() {
    let Some(s) = installed() else { return };
    let mut t = task(&s, &[], vec![]);
    for d in ["tool[1]", "tool1", "**"] {
        fs::create_dir(t.root.join(d)).unwrap();
        fs::write(t.root.join(d).join("f"), d).unwrap();
    }
    t.policy.read = vec![t.root.join("tool[1]"), t.root.join("**")];
    t.settings = t
        .policy
        .write_settings(&Root::open(&t.root).unwrap(), "srt.json")
        .unwrap();
    let script = r#"cat "$1/tool[1]/f" "$1/**/f"; echo; cat "$1/tool1/f" "$1/outside.txt"; true"#;
    let out = run(&s, &t, script, &Secrets::default()).await;
    assert!(out.starts_with("tool[1]**\n"), "{out}");
    assert!(!out.contains(CANARY) && !out.contains("tool1\n"), "{out}");
    // Linux says "No such file", macOS "Operation not permitted".
    assert_eq!(out.matches("\ncat: ").count(), 2, "{out}");
}

#[tokio::test]
async fn a_write_outside_the_worktree_fails_and_the_host_is_unchanged() {
    let Some(s) = installed() else { return };
    let t = task(&s, &[], vec![]);
    let out = run(
        &s,
        &t,
        r#"echo inside > inside.txt
           echo x > "$1/outside.txt" 2>/dev/null && echo "inside: wrote outside.txt"
           echo y > "$1/new.txt" 2>/dev/null && echo "inside: created new.txt"
           echo z > "$1/mb/ans/a.json" 2>/dev/null && echo "inside: wrote ans/"
           cat "$1/outside.txt" 2>/dev/null
           echo done"#,
        &Secrets::default(),
    )
    .await;
    assert!(out.contains("done"), "{out}");
    // Judged on the host: inside, a denied folder is a throwaway tmpfs where writes vanish.
    assert_eq!(
        fs::read_to_string(t.root.join("outside.txt")).unwrap(),
        CANARY
    );
    assert!(!t.root.join("new.txt").exists());
    assert!(!t.root.join("mb/ans/a.json").exists());
    assert!(!out.contains(CANARY), "the canary was readable: {out}");
    assert_eq!(
        fs::read_to_string(t.root.join("wt/inside.txt")).unwrap(),
        "inside\n"
    );
}

/// srt binds a carve-out back only if it resolves inside the same top-level folder, so an
/// `/etc/localtime` that links into `/usr/share/zoneinfo` is missing inside.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_child_keeps_the_hosts_time_zone() {
    let Some(s) = installed() else { return };
    let t = task(&s, &[], vec![]);
    let inside = run(&s, &t, "date '+zone: %Z %z'", &Secrets::default()).await;
    let host = std::process::Command::new("/usr/bin/date")
        .arg("+zone: %Z %z")
        .env_clear()
        .output()
        .unwrap();
    let host = String::from_utf8(host.stdout).unwrap();
    eprintln!(
        "/etc/localtime on the host: {:?}",
        fs::read_link("/etc/localtime")
    );
    assert_eq!(inside.trim(), host.trim());
}

#[tokio::test]
async fn the_child_has_a_private_home_and_none_of_the_host_environment() {
    let Some(s) = installed() else { return };
    assert!(
        std::env::var_os("CARGO").is_some(),
        "cargo sets CARGO for tests"
    );
    let t = task(&s, &[], vec![]);
    let out = run(
        &s,
        &t,
        r#"env; echo x > "$HOME/marker"; echo y > "$XDG_CONFIG_HOME/c"; echo z > "$TMPDIR/t""#,
        &Secrets::default(),
    )
    .await;
    let h = t.policy.home.display();
    for line in [
        format!("HOME={h}"),
        format!("XDG_CONFIG_HOME={h}/.config"),
        format!("XDG_DATA_HOME={h}/.local/share"),
        format!("XDG_STATE_HOME={h}/.local/state"),
        format!("XDG_CACHE_HOME={h}/.cache"),
        format!("XDG_RUNTIME_DIR={h}/.run"),
        format!("TMPDIR={h}/tmp"),
    ] {
        assert!(out.lines().any(|l| l == line), "missing {line}:\n{out}");
    }
    assert!(!out.lines().any(|l| l.starts_with("CARGO")), "{out}");
    for f in ["marker", ".config/c", "tmp/t"] {
        assert!(
            t.policy.home.join(f).exists(),
            "{f} did not land in the task home"
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sys_is_hidden_and_what_stays_visible_is_recorded() {
    let Some(s) = installed() else { return };
    let t = task(&s, &[], vec![]);
    let out = run(
        &s,
        &t,
        r#"echo "sys: $(ls -A /sys 2>&1 | tr '\n' ' ')"
           echo "sys/class/net: $(ls /sys/class/net 2>&1 | tr '\n' ' ')"
           echo "root: $(ls -A / | tr '\n' ' ')"
           echo "dev: $(ls -A /dev | tr '\n' ' ')"
           echo "proc (not pids): $(ls /proc | grep -v '^[0-9]' | tr '\n' ' ')"
           echo "proc pids: $(ls -d /proc/[0-9]* | wc -l)"
           echo "proc readable: $(for f in /proc/*; do b=${f#/proc/}
               case $b in [0-9]*|self|thread-self) continue;; esac
               [ -f "$f" ] && head -c1 "$f" >/dev/null 2>&1 && printf '%s ' "$b"; done)"
           echo "proc/net/dev: $(tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ' | tr '\n' ' ')"
           (echo 1 > /proc/sys/kernel/ns_last_pid) 2>/dev/null && echo "proc/sys: WRITTEN"
           unshare -Ur true 2>/dev/null && echo "nested userns: ALLOWED"
           echo "hostname: $(cat /proc/sys/kernel/hostname)"
           echo "mounts: $(wc -l < /proc/mounts)"
           grep -E '^(NoNewPrivs|Seccomp|CapEff):' /proc/self/status"#,
        &Secrets::default(),
    )
    .await;
    eprintln!("--- the view inside srt ---\n{out}");
    assert!(out.lines().any(|l| l == "sys: "), "{out}");
    assert!(out.contains("sys/class/net: ls: cannot access"), "{out}");
    // Its own network namespace: no host interface, even through /proc.
    assert!(out.lines().any(|l| l == "proc/net/dev: lo "), "{out}");
    assert!(!out.contains("proc/sys: WRITTEN"), "{out}");
    assert!(!out.contains("nested userns: ALLOWED"), "{out}");
    assert!(out.contains("NoNewPrivs:\t1"), "{out}");
    assert!(out.contains("Seccomp:\t2"), "{out}");
    assert!(out.contains("CapEff:\t0000000000000000"), "{out}");
}

#[tokio::test]
async fn a_masked_secret_never_shows_in_clear_inside() {
    let Some(s) = installed() else { return };
    let value = format!("sk-test-{}", std::process::id());
    let t = task(
        &s,
        &["api.example.com"],
        vec![Masked {
            name: "IGRIS_TEST_TOKEN".into(),
            inject_hosts: vec!["api.example.com".into()],
        }],
    );
    let out = run(
        &s,
        &t,
        r#"echo "seen: $IGRIS_TEST_TOKEN"; cat /proc/[0-9]*/environ 2>/dev/null | tr '\0' '\n'"#,
        &secret("IGRIS_TEST_TOKEN", &value),
    )
    .await;
    let seen = out
        .lines()
        .find_map(|l| l.strip_prefix("seen: "))
        .unwrap_or("");
    assert!(
        !seen.is_empty(),
        "the variable is gone instead of masked: {out}"
    );
    assert!(!out.contains(&value), "the secret showed in clear");
}

#[tokio::test]
async fn stopping_the_group_ends_every_sandboxed_process() {
    let Some(s) = installed() else { return };
    let t = task(&s, &[], vec![]);
    let marker = format!("3000.{}", std::process::id());
    let args: Vec<OsString> = vec![
        "-c".into(),
        format!("sleep {marker} & echo started; wait").into(),
    ];
    let mut g = s
        .spawn(
            &t.settings,
            &t.policy,
            Path::new("/bin/bash"),
            &args,
            &Secrets::default(),
            GRACE,
        )
        .unwrap();
    let out = g.child().stdout.take().unwrap();
    let line = BufReader::new(out).lines().next_line().await.unwrap();
    assert_eq!(line.as_deref(), Some("started"));
    let running = || {
        let ps = std::process::Command::new("ps")
            .args(["-A", "-o", "args="])
            .stdout(Stdio::piped())
            .output()
            .unwrap();
        String::from_utf8_lossy(&ps.stdout).contains(&format!("sleep {marker}"))
    };
    assert!(running(), "the sandboxed sleep never started");
    g.stop().await.unwrap();
    assert!(!running(), "a sandboxed process outlived the group");
}

#[cfg(target_os = "linux")]
const UNIX_SOCKET: &str = r#"grep '^Seccomp:' /proc/self/status
python3 -c 'import socket; socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); print("unix socket: created")' 2>&1 | tail -1"#;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn seccomp_is_active_and_refuses_unix_sockets() {
    let Some(s) = installed() else { return };
    let mut t = task(&s, &[], vec![]);
    let out = run(&s, &t, UNIX_SOCKET, &Secrets::default()).await;
    assert!(out.contains("Seccomp:\t2"), "{out}");
    assert!(!out.contains("unix socket: created"), "{out}");
    assert!(
        out.contains("Operation not permitted"),
        "python never tried: {out}"
    );

    // Control: a deliberately weakened copy (test-only) lets the same socket through, so
    // the check above can fail.
    let mut weak: Value = serde_json::from_str(&fs::read_to_string(&t.settings).unwrap()).unwrap();
    weak["network"]["allowAllUnixSockets"] = Value::Bool(true);
    t.settings = t.root.join("weak.json");
    fs::write(&t.settings, weak.to_string()).unwrap();
    let out = run(&s, &t, UNIX_SOCKET, &Secrets::default()).await;
    assert!(
        out.contains("unix socket: created"),
        "the control didn't create it: {out}"
    );
}

#[tokio::test]
async fn a_protected_file_in_the_writable_home_cannot_be_changed_moved_or_removed() {
    let Some(s) = installed() else { return };
    let mut t = task(&s, &[], vec![]);
    let agent = t.policy.home.join(".agent");
    fs::create_dir(&agent).unwrap();
    fs::write(agent.join("settings.json"), "{}").unwrap();
    // One protected name that exists, one that doesn't yet.
    t.policy.deny_write = vec![agent.join("settings.json"), agent.join("hooks")];
    t.settings = t
        .policy
        .write_settings(&Root::open(&t.root).unwrap(), "srt.json")
        .unwrap();
    let out = run(
        &s,
        &t,
        r#"cd "$HOME/.agent"
           echo x >> settings.json 2>/dev/null && echo "inside: appended"
           echo x > settings.json 2>/dev/null && echo "inside: overwrote"
           mv settings.json moved.json 2>/dev/null && echo "inside: renamed"
           rm -f settings.json 2>/dev/null; [ -e settings.json ] || echo "inside: deleted"
           ln -sfn /dev/null settings.json 2>/dev/null && echo "inside: replaced by a link"
           mkdir hooks 2>/dev/null && echo "inside: created hooks/"
           cd "$HOME"
           mv .agent .agent2 2>/dev/null && echo "inside: renamed the folder"
           rm -rf .agent 2>/dev/null; [ -e .agent/settings.json ] || echo "inside: deleted the folder"
           echo done"#,
        &Secrets::default(),
    )
    .await;
    assert!(out.contains("done"), "{out}");
    assert!(!out.contains("inside:"), "{out}");
    let m = fs::symlink_metadata(agent.join("settings.json")).unwrap();
    assert!(m.is_file(), "settings.json is no longer a plain file");
    assert_eq!(
        fs::read_to_string(agent.join("settings.json")).unwrap(),
        "{}"
    );
    assert!(
        fs::symlink_metadata(agent.join("hooks")).map_or(true, |m| m.len() == 0 && !m.is_dir())
    );
    assert!(!t.policy.home.join(".agent2").exists());
    assert!(!agent.join("moved.json").exists());
}

#[tokio::test]
async fn an_agents_own_variables_reach_it_but_never_replace_the_sandboxes() {
    let Some(s) = installed() else { return };
    let t = task(&s, &[], vec![]);
    let env = |pairs: &[(&str, &str)]| -> Vec<(String, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect()
    };
    let mut g = s
        .spawn_with_env(
            &t.settings,
            &t.policy,
            &env(&[("DISABLE_UPDATES", "1"), ("CLAUDE_CONFIG_DIR", "/c")]),
            Path::new("/bin/bash"),
            &[
                "-c".into(),
                "echo \"$DISABLE_UPDATES $CLAUDE_CONFIG_DIR\"".into(),
            ],
            &Secrets::default(),
            GRACE,
        )
        .unwrap();
    drop(g.child().stdin.take());
    let mut out = String::new();
    g.child()
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .await
        .unwrap();
    assert!(g.wait(LIMIT).await.unwrap().unwrap().success());
    assert_eq!(out.trim(), "1 /c");
    for bad in [
        ("HOME", "/x"),
        ("PATH", "/x"),
        ("GIT_DIR", "/x"),
        ("A=B", "x"),
        ("", "x"),
    ] {
        assert!(
            s.spawn_with_env(
                &t.settings,
                &t.policy,
                &env(&[bad]),
                Path::new("/bin/true"),
                &[],
                &Secrets::default(),
                GRACE,
            )
            .is_err(),
            "{bad:?} was accepted"
        );
    }
}

// ---- the pin built into igris --------------------------------------------------------------

#[test]
fn the_embedded_lockfile_pins_this_version_and_its_node_minimum() {
    let lock: Value = serde_json::from_str(srt::PACKAGE_LOCK).unwrap();
    let pkg = &lock["packages"][format!("node_modules/{}", srt::PACKAGE)];
    assert_eq!(pkg["version"], srt::VERSION);
    assert!(pkg["integrity"].as_str().unwrap().starts_with("sha512-"));
    let (major, minor, patch) = srt::NODE_MIN;
    assert_eq!(pkg["engines"]["node"], format!(">={major}.{minor}.{patch}"));
    let meta: Value = serde_json::from_str(srt::PACKAGE_JSON).unwrap();
    assert_eq!(meta["dependencies"][srt::PACKAGE], srt::VERSION);
}

/// srt is started with only the absolute folders of `PATH`: an empty or relative entry would
/// find programs in the task's worktree, where srt starts, outside the sandbox.
#[test]
fn srt_gets_only_absolute_path_entries() {
    use std::ffi::OsStr;
    assert_eq!(
        srt::absolute_path(Some(OsStr::new(".::bin:/usr/bin::/bin:./x"))),
        Some("/usr/bin:/bin".into())
    );
    assert_eq!(srt::absolute_path(Some(OsStr::new(".:"))), None);
    assert_eq!(srt::absolute_path(None), None);
}
