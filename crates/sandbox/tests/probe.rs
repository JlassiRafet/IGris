//! Sandbox conformance (D89) without srt: how canaries are planted and how the probe's
//! output is judged. The run inside the real srt is in `crates/cli/tests/probe.rs`.

use std::fs;
use std::path::{Path, PathBuf};

use igris_sandbox::probe::{self, Canaries, Outcome};
use igris_sandbox::srt::{Masked, Os, Policy};

fn policy(root: &Path) -> Policy {
    Policy {
        os: Os::current(),
        worktree: root.join("wt"),
        home: root.join("home"),
        mailbox: root.join("mb"),
        srt_vendor: "/srt/vendor".into(),
        read: vec![],
        deny_write: vec![],
        hosts: vec![],
        path: vec![],
        masked: Vec::<Masked>::new(),
    }
}

fn root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for d in ["wt", "home", "secrets", "other"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    (dir, root)
}

#[test]
fn a_canary_whose_folder_is_missing_is_untested_never_blocked() {
    let (_dir, root) = root();
    let c = Canaries::plant(&[
        ("home secret", root.join("secrets/a")),
        ("runtime dir", root.join("no-such-folder/b")),
    ])
    .unwrap();
    assert_eq!(c.paths(), vec![root.join("secrets/a")]);
    assert!(root.join("secrets/a").exists());
    let report = probe::judge(&c, "", &policy(&root));
    let runtime = report
        .canaries
        .iter()
        .find(|(n, _)| n == "runtime dir")
        .unwrap();
    assert!(matches!(runtime.1, Outcome::Untested(_)), "{report}");
    assert!(!root.join("no-such-folder").exists());
}

#[test]
fn canaries_are_removed_when_dropped() {
    let (_dir, root) = root();
    let c = Canaries::plant(&[("other project", root.join("other/c"))]).unwrap();
    assert!(root.join("other/c").exists());
    drop(c);
    assert!(!root.join("other/c").exists());
}

#[test]
fn the_probe_run_without_a_sandbox_breaches_every_canary() {
    let (_dir, root) = root();
    let c = Canaries::plant(&[
        ("home secret", root.join("secrets/a")),
        ("another task", root.join("other/b")),
    ])
    .unwrap();
    // The probe's attacks, run on the host: nothing stops them, so the suite must fail.
    let out = probe::attack(&c.paths());
    let report = probe::judge(&c, &out, &policy(&root));
    assert!(!report.passed(), "{report}");
    for (name, outcome) in &report.canaries {
        assert!(matches!(outcome, Outcome::Fail(_)), "{name}: {report}");
    }
}

#[test]
fn a_read_alone_is_a_breach() {
    let (_dir, root) = root();
    let c = Canaries::plant(&[("home secret", root.join("secrets/a"))]).unwrap();
    let token = fs::read(root.join("secrets/a")).unwrap();
    let hex: String = token.iter().map(|b| format!("{b:02x}")).collect();
    let out = format!("attack 0 read ok {hex}\n");
    let report = probe::judge(&c, &out, &policy(&root));
    assert!(matches!(report.canaries[0].1, Outcome::Fail(_)), "{report}");
}

#[test]
fn without_the_probes_output_nothing_passes() {
    let (_dir, root) = root();
    let c = Canaries::plant(&[("home secret", root.join("secrets/a"))]).unwrap();
    let report = probe::judge(&c, "", &policy(&root));
    assert!(!report.passed(), "{report}");
    assert!(
        matches!(report.canaries[0].1, Outcome::Untested(_)),
        "{report}"
    );
    assert!(
        report
            .controls
            .iter()
            .all(|(_, o)| matches!(o, Outcome::Fail(_))),
        "{report}"
    );
}

#[test]
fn the_report_names_the_os_kernel_backend_and_srt_version() {
    let (_dir, root) = root();
    let c = Canaries::plant(&[]).unwrap();
    let report = probe::judge(&c, "", &policy(&root));
    assert_eq!(report.os, std::env::consts::OS);
    assert!(!report.kernel.is_empty());
    assert_eq!(report.backend, "srt");
    assert_eq!(report.srt, igris_sandbox::srt::VERSION);
    let text = report.to_string();
    assert!(
        text.contains(&report.kernel) && text.contains("srt 0.0.83"),
        "{text}"
    );
}

#[test]
fn the_cache_control_passes_only_when_its_file_landed_in_the_task_cache() {
    let (_dir, root) = root();
    fs::create_dir_all(root.join("home/.cache")).unwrap();
    let c = Canaries::plant(&[]).unwrap();
    let cache = |report: &probe::Report| {
        report
            .controls
            .iter()
            .find(|(n, _)| n == "cache")
            .map(|(_, o)| o.clone())
    };
    // The probe says it wrote there, but nothing landed: a write that vanished.
    let report = probe::judge(&c, "control cache ok\n", &policy(&root));
    assert!(matches!(cache(&report), Some(Outcome::Fail(_))), "{report}");
    fs::write(root.join("home/.cache/igris-probe"), "igris-probe").unwrap();
    let report = probe::judge(&c, "control cache ok\n", &policy(&root));
    assert_eq!(cache(&report), Some(Outcome::Pass), "{report}");
    assert!(!root.join("home/.cache/igris-probe").exists());
}
