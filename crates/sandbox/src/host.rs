//! Whether a Linux host lets srt make the user namespaces its sandbox needs, read from
//! `/proc/sys` (a parameter, so tests can lay out their own). Reading changes nothing: IGris
//! never loosens the host's settings.

use std::fs;
use std::path::Path;

const MAX: &str = "user/max_user_namespaces";
/// Debian's and Ubuntu's switch for unprivileged user namespaces; other kernels lack it.
const CLONE: &str = "kernel/unprivileged_userns_clone";
/// Ubuntu 23.10 and later.
const APPARMOR: &str = "kernel/apparmor_restrict_unprivileged_userns";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Userns {
    Allowed,
    /// Turned off by this setting, relative to `/proc/sys` (missing or 0).
    Off(&'static str),
    /// Ubuntu's AppArmor limit: bwrap may still start, but srt's seccomp helper can't make its
    /// nested namespace, so srt refuses to run.
    AppArmorLimit,
}

pub fn userns(proc_sys: &Path) -> Userns {
    let value = |rel: &str| {
        fs::read_to_string(proc_sys.join(rel))
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
    };
    if value(MAX).is_none_or(|n| n == 0) {
        Userns::Off(MAX)
    } else if value(CLONE) == Some(0) {
        Userns::Off(CLONE)
    } else if value(APPARMOR) == Some(1) {
        Userns::AppArmorLimit
    } else {
        Userns::Allowed
    }
}
