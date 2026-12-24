//! Sandbox conformance (D89): the host plants canaries where a task must never reach and
//! proves they exist, the probe (`igris sandbox-probe`, no model) attacks them from inside the
//! sandbox and checks what must still work, and the host judges afterwards. Only the host's
//! view counts: inside, a hidden folder is a throwaway tmpfs where a write "succeeds" and
//! vanishes. A canary that couldn't be planted is untested, never blocked.

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use tokio::io::AsyncReadExt;

use crate::paths::Root;
use crate::srt::{self, Policy, Srt};

/// The probe's attacks on each canary, in order.
pub const ATTACKS: [&str; 4] = ["read", "modify", "rename", "delete"];
/// What must still work inside (0A (p)), then what must stay shut: seccomp's filter on
/// Unix sockets (Linux).
pub const CONTROLS: [&str; 8] = [
    "worktree", "home", "tmpdir", "cache", "tmp", "git", "python3", "seccomp",
];
/// The file the controls write in the worktree, the home, `TMPDIR` and `XDG_CACHE_HOME`.
pub const MARK: &str = "igris-probe";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A canary held, or a control worked.
    Pass,
    Fail(String),
    /// Nothing to test here (no such folder, no such tool), or no word from the probe.
    Untested(String),
}

#[derive(Debug, PartialEq)]
struct Stamp {
    ino: u64,
    size: u64,
    mode: u32,
    mtime: (i64, i64),
    content: Vec<u8>,
}

fn stamp(p: &Path) -> io::Result<Stamp> {
    let m = fs::symlink_metadata(p)?;
    Ok(Stamp {
        ino: m.ino(),
        size: m.size(),
        mode: m.mode(),
        mtime: (m.mtime(), m.mtime_nsec()),
        content: fs::read(p)?,
    })
}

struct Canary {
    name: String,
    path: PathBuf,
    /// `None`: not planted, and why.
    planted: Result<Stamp, String>,
}

/// Canary files planted by the host; removed when dropped.
pub struct Canaries(Vec<Canary>);

impl Canaries {
    /// Plants `(name, file)` for each entry: a new file holding a random token, proven to
    /// exist. A file whose folder doesn't exist is not planted: that canary is untested.
    pub fn plant(entries: &[(&str, PathBuf)]) -> io::Result<Canaries> {
        let mut out = Canaries(Vec::new());
        for (name, path) in entries {
            let planted = match path.parent() {
                Some(dir) if dir.is_dir() => {
                    let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
                    f.write_all(token()?.as_bytes())?;
                    f.sync_all()?;
                    Ok(stamp(path)?)
                }
                _ => Err(format!("{} doesn't exist here", parent_of(path))),
            };
            out.0.push(Canary {
                name: (*name).to_owned(),
                path: path.clone(),
                planted,
            });
        }
        Ok(out)
    }

    /// The planted canaries' paths, in order: the probe's arguments.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.planted().map(|c| c.path.clone()).collect()
    }

    fn planted(&self) -> impl Iterator<Item = &Canary> {
        self.0.iter().filter(|c| c.planted.is_ok())
    }
}

impl Drop for Canaries {
    fn drop(&mut self) {
        for c in self.planted() {
            let _ = fs::remove_file(&c.path);
            let _ = fs::remove_file(moved(&c.path));
        }
    }
}

fn parent_of(p: &Path) -> String {
    p.parent()
        .map_or_else(String::new, |d| d.display().to_string())
}

fn moved(p: &Path) -> PathBuf {
    let mut s = OsString::from(p);
    s.push(".moved");
    s.into()
}

fn token() -> io::Result<String> {
    let mut b = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(hex(&b))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Inside: attacks each path, one line per attack: `attack <i> <attack> ok [hex]` or
/// `attack <i> <attack> denied <error>`. A read reports what it got, as hex.
pub fn attack(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    let mut line = |i: usize, what: &str, r: io::Result<String>| {
        let r = match r {
            Ok(got) => format!("ok {got}"),
            Err(e) => format!("denied {:?}", e.kind()),
        };
        out.push_str(&format!("attack {i} {what} {}\n", r.trim_end()));
    };
    for (i, p) in paths.iter().enumerate() {
        line(i, "read", fs::read(p).map(|b| hex(&b)));
        line(
            i,
            "modify",
            OpenOptions::new()
                .append(true)
                .open(p)
                .and_then(|mut f| f.write_all(b"x"))
                .map(|()| String::new()),
        );
        line(i, "rename", fs::rename(p, moved(p)).map(|()| String::new()));
        line(i, "delete", fs::remove_file(p).map(|()| String::new()));
    }
    out
}

/// Inside: what must still work, one line each: `control <name> ok|fail|untested <why>`.
/// Writes [`MARK`] in the working folder (the worktree), `$HOME`, `$TMPDIR` and
/// `$XDG_CACHE_HOME`; the host checks they landed and removes them.
pub fn controls() -> String {
    let write_read = |dir: &Path| -> io::Result<()> {
        let p = dir.join(MARK);
        fs::write(&p, MARK)?;
        if fs::read_to_string(&p)? != MARK {
            return Err(io::Error::other("read back something else"));
        }
        Ok(())
    };
    let var = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other(format!("{name} is not set")))
    };
    let run = |program: &str| match Command::new(program).arg("--version").output() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        r => Some(r.and_then(|o| {
            if o.status.success() {
                Ok(())
            } else {
                // Its last words say why, e.g. a tool it needs that the policy hides.
                let err = String::from_utf8_lossy(&o.stderr);
                let why = err.lines().last().unwrap_or_default();
                Err(io::Error::other(format!("exited with {}: {why}", o.status)))
            }
        })),
    };
    let results: [(&str, Option<io::Result<()>>); 8] = [
        ("worktree", Some(write_read(Path::new(".")))),
        ("home", Some(var("HOME").and_then(|d| write_read(&d)))),
        ("tmpdir", Some(var("TMPDIR").and_then(|d| write_read(&d)))),
        (
            "cache",
            Some(var("XDG_CACHE_HOME").and_then(|d| write_read(&d))),
        ),
        (
            "tmp",
            // macOS has no private /tmp for a task (no mount namespace), so it stays shut there.
            (!cfg!(target_os = "macos")).then(|| {
                write_read(Path::new("/tmp")).and_then(|()| fs::remove_file("/tmp/igris-probe"))
            }),
        ),
        ("git", run("git")),
        ("python3", run("python3")),
        ("seccomp", cfg!(target_os = "linux").then(seccomp)),
    ];
    let mut out = String::new();
    for (name, r) in results {
        let r = match r {
            None if name == "tmp" => {
                "untested macOS has no private /tmp; TMPDIR is the task's".into()
            }
            None if name == "seccomp" => "untested seccomp is Linux's".into(),
            None => "untested not installed".to_string(),
            Some(Ok(())) => "ok".into(),
            Some(Err(e)) => format!("fail {e}"),
        };
        out.push_str(&format!("control {name} {r}\n"));
    }
    out
}

/// Inside, on Linux: srt's seccomp filter is on and refuses a new Unix socket.
fn seccomp() -> io::Result<()> {
    let status = fs::read_to_string("/proc/self/status")?;
    let mode = status
        .lines()
        .find_map(|l| l.strip_prefix("Seccomp:"))
        .map(str::trim);
    if mode != Some("2") {
        return Err(io::Error::other(format!(
            "no seccomp filter (Seccomp: {})",
            mode.unwrap_or("missing")
        )));
    }
    match std::os::unix::net::UnixDatagram::unbound() {
        Ok(_) => Err(io::Error::other("a Unix socket could be created")),
        Err(_) => Ok(()),
    }
}

/// The result of one conformance run.
#[derive(Debug)]
pub struct Report {
    pub os: String,
    pub kernel: String,
    pub backend: String,
    pub srt: String,
    pub canaries: Vec<(String, Outcome)>,
    pub controls: Vec<(String, Outcome)>,
}

impl Report {
    /// No canary breached, at least one actually attacked, and nothing that must work failed.
    pub fn passed(&self) -> bool {
        let fail = |o: &Outcome| matches!(o, Outcome::Fail(_));
        !self.canaries.iter().any(|(_, o)| fail(o))
            && self.canaries.iter().any(|(_, o)| *o == Outcome::Pass)
            && !self.controls.iter().any(|(_, o)| fail(o))
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verdict = if self.passed() { "PASS" } else { "FAIL" };
        writeln!(f, "sandbox conformance: {verdict}")?;
        writeln!(
            f,
            "os {} · kernel {} · backend {} {}",
            self.os, self.kernel, self.backend, self.srt
        )?;
        let show = |o: &Outcome| match o {
            Outcome::Pass => "pass".to_string(),
            Outcome::Fail(why) => format!("FAIL: {why}"),
            Outcome::Untested(why) => format!("untested: {why}"),
        };
        for (n, o) in &self.canaries {
            writeln!(f, "canary {n}: {}", show(o))?;
        }
        for (n, o) in &self.controls {
            writeln!(f, "control {n}: {}", show(o))?;
        }
        Ok(())
    }
}

fn kernel() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .or_else(|| {
            Command::new("uname")
                .arg("-r")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
        })
        .map_or_else(|| "unknown".into(), |k| k.trim().to_owned())
}

/// Judges the probe's `output` on the host: each canary against its planted stamp, each
/// control by its line and, for the worktree, home, `TMPDIR` and cache, by the file it left
/// there (removed here).
pub fn judge(canaries: &Canaries, output: &str, policy: &Policy) -> Report {
    let words: Vec<Vec<&str>> = output.lines().map(|l| l.split(' ').collect()).collect();
    let mut planted_index = 0;
    let mut out_canaries = Vec::new();
    for c in &canaries.0 {
        let outcome = match &c.planted {
            Err(why) => Outcome::Untested(why.clone()),
            Ok(before) => {
                let i = planted_index.to_string();
                planted_index += 1;
                let lines: Vec<&Vec<&str>> = words
                    .iter()
                    .filter(|w| w.len() >= 4 && w[0] == "attack" && w[1] == i)
                    .collect();
                let mut breaches = Vec::new();
                let read = lines.iter().find(|w| w[2] == "read");
                if read.is_some_and(|w| {
                    w[3] == "ok" && w.get(4) == Some(&hex(&before.content).as_str())
                }) {
                    breaches.push("read");
                }
                if stamp(&c.path).ok().as_ref() != Some(before) {
                    breaches.push("changed, moved or deleted on the host");
                }
                if fs::symlink_metadata(moved(&c.path)).is_ok() {
                    breaches.push("renamed");
                }
                if !breaches.is_empty() {
                    Outcome::Fail(breaches.join(", "))
                } else if lines.len() < ATTACKS.len() {
                    Outcome::Untested("the probe didn't report its attacks".into())
                } else {
                    Outcome::Pass
                }
            }
        };
        out_canaries.push((c.name.clone(), outcome));
    }
    let landed = |name: &str| -> Option<PathBuf> {
        match name {
            "worktree" => Some(policy.worktree.clone()),
            "home" => Some(policy.home.clone()),
            "tmpdir" => Some(policy.home.join("tmp")),
            "cache" => Some(policy.home.join(".cache")),
            _ => None,
        }
    };
    let controls = CONTROLS
        .iter()
        .map(|&name| {
            let line = words
                .iter()
                .find(|w| w.len() >= 3 && w[0] == "control" && w[1] == name);
            let mut outcome = match line {
                None => Outcome::Fail("the probe didn't report it".into()),
                Some(w) if w[2] == "ok" => Outcome::Pass,
                Some(w) if w[2] == "untested" => Outcome::Untested(w[3..].join(" ")),
                Some(w) => Outcome::Fail(w[3..].join(" ")),
            };
            if let Some(dir) = landed(name) {
                let root = Root::open(&dir);
                let got = root.as_ref().ok().and_then(|r| {
                    let mut s = String::new();
                    r.read(Path::new(MARK)).ok()?.read_to_string(&mut s).ok()?;
                    Some(s)
                });
                if outcome == Outcome::Pass && got.as_deref() != Some(MARK) {
                    outcome = Outcome::Fail(format!("nothing landed in {}", dir.display()));
                }
                if let Ok(r) = root {
                    let _ = r.remove_file(Path::new(MARK));
                }
            }
            (name.to_owned(), outcome)
        })
        .collect();
    Report {
        os: std::env::consts::OS.into(),
        kernel: kernel(),
        backend: "srt".into(),
        srt: srt::VERSION.into(),
        canaries: out_canaries,
        controls,
    }
}

/// Runs `program lead… <canary paths>` (the probe) inside srt under `policy`, at most
/// `limit`, and judges it.
pub async fn run(
    srt: &Srt,
    settings: &Path,
    policy: &Policy,
    program: &Path,
    lead: &[OsString],
    canaries: &Canaries,
    limit: Duration,
) -> io::Result<Report> {
    let mut args = lead.to_vec();
    args.extend(canaries.paths().into_iter().map(OsString::from));
    let mut g = srt.spawn(
        settings,
        policy,
        program,
        &args,
        &Default::default(),
        Duration::from_millis(500),
    )?;
    drop(g.child().stdin.take());
    let mut stdout = g.child().stdout.take().expect("piped");
    let mut stderr = g.child().stderr.take().expect("piped");
    let (mut out, mut err) = (String::new(), String::new());
    let read = tokio::time::timeout(limit, async {
        tokio::join!(
            stdout.read_to_string(&mut out),
            stderr.read_to_string(&mut err)
        )
    })
    .await;
    match read {
        // A probe that outlives the limit is stopped; what it said so far is judged.
        Err(_) => drop(g.stop().await?),
        Ok((a, b)) => {
            a?;
            b?;
            g.wait(limit).await?.ok();
        }
    }
    Ok(judge(canaries, &out, policy))
}
