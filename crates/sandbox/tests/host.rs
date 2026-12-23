//! Reading whether the host lets srt make user namespaces, from a `/proc/sys` laid out in a
//! temp folder.

use std::fs;

use igris_sandbox::host::{self, Userns};

fn proc_sys(knobs: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (rel, value) in knobs {
        let p = dir.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, format!("{value}\n")).unwrap();
    }
    dir
}

const MAX: &str = "user/max_user_namespaces";
const CLONE: &str = "kernel/unprivileged_userns_clone";
const APPARMOR: &str = "kernel/apparmor_restrict_unprivileged_userns";

#[test]
fn namespaces_are_allowed_when_the_kernel_allows_some_and_nothing_restricts_them() {
    let d = proc_sys(&[(MAX, "63413")]);
    assert_eq!(host::userns(d.path()), Userns::Allowed);
    let d = proc_sys(&[(MAX, "63413"), (CLONE, "1"), (APPARMOR, "0")]);
    assert_eq!(host::userns(d.path()), Userns::Allowed);
}

#[test]
fn ubuntus_apparmor_limit_is_detected() {
    let d = proc_sys(&[(MAX, "63413"), (CLONE, "1"), (APPARMOR, "1")]);
    assert_eq!(host::userns(d.path()), Userns::AppArmorLimit);
}

#[test]
fn namespaces_turned_off_name_the_setting() {
    let d = proc_sys(&[(MAX, "0")]);
    assert_eq!(host::userns(d.path()), Userns::Off(MAX));
    let d = proc_sys(&[(MAX, "63413"), (CLONE, "0")]);
    assert_eq!(host::userns(d.path()), Userns::Off(CLONE));
    // A kernel built without user namespaces has no such file.
    let d = proc_sys(&[]);
    assert_eq!(host::userns(d.path()), Userns::Off(MAX));
}

#[test]
fn reading_changes_nothing() {
    let d = proc_sys(&[(MAX, "63413"), (APPARMOR, "1")]);
    host::userns(d.path());
    assert_eq!(fs::read_to_string(d.path().join(APPARMOR)).unwrap(), "1\n");
    assert!(!d.path().join(CLONE).exists());
}
