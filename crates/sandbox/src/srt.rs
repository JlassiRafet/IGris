//! Runs a child inside srt (Anthropic's sandbox runtime: bubblewrap on Linux, Seatbelt on
//! macOS) with a per-task policy:
//!
//! - root-deny: nothing is readable but the OS carve-outs below and the task's own paths; the
//!   worktree, the task's `req/` and its home are the only writable paths;
//! - on Linux `/sys` is denied too (srt leaves the host's in view otherwise);
//! - srt starts from a cleared environment, and the child gets a private `HOME`, XDG folders
//!   and `TMPDIR` inside the task home;
//! - no network but the listed hosts, through srt's proxy;
//! - a secret reaches srt only if srt masks it, injected only at exact listed hosts.
//!
//! There is no path around srt here: if srt can't set the sandbox up, it refuses to run.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use igris_contracts::Secrets;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::paths::Root;
use crate::process::Group;

/// The npm package and the one version IGris has tested (never `latest`).
pub const PACKAGE: &str = "@anthropic-ai/sandbox-runtime";
pub const VERSION: &str = "0.0.83";
/// The oldest Node.js srt [`VERSION`] runs on (its `engines`).
pub const NODE_MIN: (u32, u32, u32) = (22, 12, 0);
/// The npm project that pins srt, built into igris: `npm ci --ignore-scripts` from it installs
/// exactly [`VERSION`] and checks every package against the lockfile's integrity.
pub const PACKAGE_JSON: &str = include_str!("../srt/package.json");
pub const PACKAGE_LOCK: &str = include_str!("../srt/package-lock.json");
/// [`tree_sha256`] of the `node_modules` that `npm ci --ignore-scripts` makes from
/// [`PACKAGE_LOCK`]. A test checks it against the pinned install CI makes; when the pin
/// changes, that test prints the new value.
pub const TREE_SHA256: &str = "013d235dc9a5cf670f8f26b14e81bd925b3438bcfab8ea6e493f6690d9561187";

/// System paths a Linux child may read. `/proc` and `/dev` are srt's own (the sandbox's
/// processes; 14 standard devices). No `/etc/resolv.conf`: there is no DNS inside (names go
/// through srt's proxy), and srt can't show it when it links outside `/etc`, as it usually does.
const LINUX_READ: &[&str] = &[
    "/usr",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/hosts",
    "/etc/passwd",
    "/etc/group",
    "/etc/nsswitch.conf",
    "/etc/localtime",
    "/etc/ld.so.cache",
];

/// The task's own git store, relative to the task home: the child's `GIT_DIR`, with the
/// worktree as `GIT_WORK_TREE` (D135).
pub const GIT_STORE: &str = ".igris-git";

/// srt 0.0.83 validates its settings with zod 3, which walks every element of a list before
/// any size check (GHSA-mrhx-c7xc-m3w5). IGris writes the file, and keeps it small: at most
/// `MAX_LIST` entries in any list it fills, and `MAX_SETTINGS` bytes in all.
pub const MAX_LIST: usize = 64;
pub const MAX_SETTINGS: usize = 64 * 1024;

/// macOS's own list (Seatbelt), not a copy of Linux's.
const MACOS_READ: &[&str] = &[
    "/usr",
    "/bin",
    "/System",
    "/Library",
    "/private/etc",
    "/etc",
    "/dev",
    "/private/var/db/dyld",
];

/// macOS's `/usr/bin/git` (and other developer tools) is a shim that runs the tool from the
/// developer folder `xcode-select` chose, named by a link: `/var/select/developer_dir` on
/// current macOS, `/var/db/xcode_select_link` on older ones. Reaching either goes through
/// the link `/var` itself. For the task's `read` list: `/var` (a link, so only the link is
/// readable, not `/private/var`), each of those links that exists, and the folder it names;
/// for a folder inside an app (`<app>/Contents/Developer`), the whole app, whose
/// `Info.plist` and version files the shim reads too. Empty elsewhere, or with no such link (the Command Line Tools live under `/Library`,
/// already readable).
pub fn macos_developer_dir() -> Vec<PathBuf> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for link in [
        "/private/var/select/developer_dir",
        "/private/var/db/xcode_select_link",
    ] {
        let link = Path::new(link);
        if link.is_symlink() {
            out.push(link.to_owned());
            if let Some(dir) = resolved(link).ok().filter(|d| d.is_dir()) {
                let app = Some(&dir)
                    .filter(|d| d.ends_with("Contents/Developer"))
                    .and_then(|d| d.ancestors().nth(2))
                    .filter(|a| a.extension().is_some_and(|e| e == "app"));
                out.push(app.map_or(dir.clone(), Path::to_path_buf));
            }
        }
    }
    if !out.is_empty() && Path::new("/var").is_symlink() {
        out.insert(0, PathBuf::from("/var"));
    }
    out.dedup();
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Macos,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        }
    }
}

/// An environment variable srt replaces with a sentinel inside, and swaps back only in
/// requests to `inject_hosts`, each an exact host from the policy's `hosts`.
#[derive(Clone, Debug)]
pub struct Masked {
    pub name: String,
    pub inject_hosts: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Policy {
    pub os: Os,
    pub worktree: PathBuf,
    /// The task home: the child's `HOME`, XDG folders and `TMPDIR` (see [`prepare_home`]).
    pub home: PathBuf,
    /// `<runtime>/mailbox/<task>`, holding `req/`, `ans/` and `srt-tmp/`.
    pub mailbox: PathBuf,
    /// srt's `vendor/` ([`Srt::vendor`]): its seccomp helper must stay readable on Linux.
    pub srt_vendor: PathBuf,
    /// The agent's own read-only files (its binary, its config).
    pub read: Vec<PathBuf>,
    /// Folders before the system's on the child's `PATH`, each inside one it can read.
    pub path: Vec<PathBuf>,
    pub deny_write: Vec<PathBuf>,
    /// Hosts reachable through srt's proxy; nothing else is.
    pub hosts: Vec<String>,
    pub masked: Vec<Masked>,
}

impl Policy {
    /// srt's settings for this task. Refuses a read rule over `req/` (srt would make it
    /// read-only) and a mask without exact, allowed injection hosts.
    pub fn settings(&self) -> io::Result<Value> {
        let lists = [
            ("hosts", self.hosts.len()),
            ("read", self.read.len()),
            ("path", self.path.len()),
            ("deny_write", self.deny_write.len()),
            ("masked", self.masked.len()),
        ];
        let inject = self
            .masked
            .iter()
            .map(|m| ("inject_hosts", m.inject_hosts.len()));
        if let Some((what, n)) = lists.into_iter().chain(inject).find(|(_, n)| *n > MAX_LIST) {
            return Err(refused(format!(
                "{what} has {n} entries; the limit is {MAX_LIST}"
            )));
        }
        let req = self.mailbox.join("req");
        let (deny_read, system, vendor): (&[&str], _, _) = match self.os {
            Os::Linux => (&["/", "/sys"], LINUX_READ, Some(&self.srt_vendor)),
            Os::Macos => (&["/"], MACOS_READ, None),
        };
        // `ans/` and `srt-tmp/` one by one: never their parent, which holds `req/`.
        let (ans, tmp) = (self.mailbox.join("ans"), self.mailbox.join("srt-tmp"));
        let mut read: Vec<&Path> = system.iter().map(Path::new).collect();
        read.extend([&*self.worktree, &*self.home, &ans, &tmp]);
        read.extend(vendor.map(PathBuf::as_path));
        read.extend(self.read.iter().map(PathBuf::as_path));
        // Compared where srt will bind them: `req/..` or a link to the mailbox is the mailbox.
        let req_at = resolved(&req)?;
        for p in &read {
            if req_at.starts_with(resolved(p)?) {
                return Err(refused(format!(
                    "a read rule for {} would make the request folder read-only",
                    p.display()
                )));
            }
        }
        let mut deny_write = vec![self.worktree.join(".git")];
        deny_write.extend(self.deny_write.iter().cloned());
        let mut network = json!({
            "allowedDomains": self.hosts,
            "deniedDomains": [],
            "strictAllowlist": true,
        });
        let mut settings = json!({
            "network": {},
            "filesystem": {
                "denyRead": deny_read,
                "allowRead": strings(&read)?,
                "allowWrite": strings(&[&*self.worktree, &req, &*self.home])?,
                // The worktree's `.git` is git's link to the host's records: never the agent's.
                "denyWrite": strings(&deny_write.iter().map(PathBuf::as_path).collect::<Vec<_>>())?,
            },
        });
        if !self.masked.is_empty() {
            for m in &self.masked {
                let exact =
                    |h: &String| !h.is_empty() && !h.contains('*') && self.hosts.contains(h);
                if m.inject_hosts.is_empty() || !m.inject_hosts.iter().all(exact) {
                    return Err(refused(format!(
                        "{} must be injected only at exact hosts the task may reach",
                        m.name
                    )));
                }
            }
            // srt can only swap a sentinel back inside a request it can read.
            network["tlsTerminate"] = json!({});
            settings["credentials"] = json!({ "envVars": self.masked.iter().map(|m| json!({
                "name": m.name, "mode": "mask", "injectHosts": m.inject_hosts,
            })).collect::<Vec<_>>() });
        }
        settings["network"] = network;
        let size = serde_json::to_vec_pretty(&settings)?.len();
        if size > MAX_SETTINGS {
            return Err(refused(format!(
                "the settings are {size} bytes; the limit is {MAX_SETTINGS}"
            )));
        }
        Ok(settings)
    }

    /// Writes [`Policy::settings`] to `name` beneath `dir`, outside anything the child can read.
    pub fn write_settings(&self, dir: &Root, name: &str) -> io::Result<PathBuf> {
        let mut f = dir.write(Path::new(name))?;
        serde_json::to_writer_pretty(&mut f, &self.settings()?)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        Ok(dir.path().join(name))
    }

    /// The child's whole own environment; srt adds only its proxy and sentinel variables.
    fn child_env(&self) -> Vec<(&'static str, PathBuf)> {
        let mut path = OsString::new();
        for dir in &self.path {
            path.push(dir);
            path.push(":");
        }
        path.push("/usr/bin:/bin");
        let h = |rel: &str| self.home.join(rel);
        let mut env = vec![
            ("HOME", self.home.clone()),
            ("XDG_CONFIG_HOME", h(".config")),
            ("XDG_DATA_HOME", h(".local/share")),
            ("XDG_STATE_HOME", h(".local/state")),
            ("XDG_CACHE_HOME", h(".cache")),
            ("XDG_RUNTIME_DIR", h(".run")),
            ("TMPDIR", h("tmp")),
            ("PATH", path.into()),
            ("GIT_DIR", h(GIT_STORE)),
            ("GIT_WORK_TREE", self.worktree.clone()),
        ];
        env.extend(self.time_zone().map(|tz| ("TZ", tz)));
        env
    }

    /// srt binds a carve-out back only if it resolves inside the same top-level folder, so an
    /// `/etc/localtime` linking into `/usr` is missing inside; `TZ=:<zone file>` names it.
    fn time_zone(&self) -> Option<PathBuf> {
        let link = Path::new("/etc/localtime");
        if self.os != Os::Linux || !link.is_symlink() {
            return None;
        }
        let zone = resolved(link)
            .ok()
            .filter(|z| z.starts_with("/usr") && z.is_file())?;
        let mut tz = OsString::from(":");
        tz.push(zone);
        Some(tz.into())
    }
}

/// The absolute folders of a `PATH` value, in order, as the `PATH` srt is given; `None`
/// when none is left. An empty or relative entry is dropped: it would name a folder relative
/// to wherever a program starts.
pub fn absolute_path(var: Option<&std::ffi::OsStr>) -> Option<OsString> {
    let dirs: Vec<PathBuf> = std::env::split_paths(var?)
        .filter(|d| d.is_absolute())
        .collect();
    if dirs.is_empty() {
        return None;
    }
    std::env::join_paths(dirs).ok()
}

/// Creates the task home's XDG folders and `tmp`, owner-only, never through a link.
pub fn prepare_home(home: &Root) -> io::Result<()> {
    for d in [
        ".config",
        ".local/share",
        ".local/state",
        ".cache",
        ".run",
        "tmp",
    ] {
        home.create_private_dir_all(Path::new(d))?;
    }
    Ok(())
}

/// The pinned srt installed in `dir` by `npm ci` from [`PACKAGE_JSON`] and [`PACKAGE_LOCK`]:
/// both files as built into IGris, and `dir/node_modules` exactly the files npm installs
/// from them ([`TREE_SHA256`]): nothing edited, missing or added.
pub fn installed(dir: &Path) -> io::Result<Srt> {
    use std::os::unix::fs::PermissionsExt;
    let modules = dir.join("node_modules");
    for d in [dir, &modules] {
        let m = fs::symlink_metadata(d)?;
        if m.is_symlink() {
            return Err(refused(format!(
                "{} is a link; IGris runs srt only from its own folder",
                d.display()
            )));
        }
        if m.permissions().mode() & 0o002 != 0 {
            return Err(refused(format!(
                "others can write to {}, so it may not be what npm installed",
                d.display()
            )));
        }
    }
    // The walk reads only regular files, so a pipe or device anywhere is refused unread.
    if tree_sha256(&modules)? != TREE_SHA256 {
        // Another version names the problem best.
        Srt::at(&modules.join(".bin/srt"))?;
        // After an upgrade that moves the pin, nobody touched the files.
        let lock = dir.join("package-lock.json");
        if fs::symlink_metadata(&lock).is_ok_and(|m| m.is_file())
            && fs::read(&lock)? != PACKAGE_LOCK.as_bytes()
        {
            return Err(refused(format!(
                "another version of IGris installed the srt in {}, and this one needs newer or \
                 other packages",
                dir.display()
            )));
        }
        return Err(refused(format!(
            "the files in {} aren't the files npm installs for srt {VERSION}: something \
             changed, removed or added them",
            modules.display()
        )));
    }
    for (name, text) in [
        ("package.json", PACKAGE_JSON),
        ("package-lock.json", PACKAGE_LOCK),
    ] {
        let path = dir.join(name);
        if !fs::symlink_metadata(&path)?.is_file() || fs::read(&path)? != text.as_bytes() {
            return Err(refused(format!(
                "{} isn't the one built into IGris",
                path.display()
            )));
        }
    }
    let srt = Srt::at(&modules.join(".bin/srt"))?;
    Ok(srt)
}

/// A SHA-256 over every folder, file and link beneath `root` (but npm's own notes in
/// `root/.package-lock.json`), in path order: each path with its kind, a file's executable
/// bit and content hash, a link's target. Links are never followed; any other kind of entry,
/// and an entry anyone may write to, is refused.
pub fn tree_sha256(root: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
    let mut entries: Vec<Vec<u8>> = Vec::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        for e in fs::read_dir(root.join(&rel))? {
            let e = e?;
            let rel = rel.join(e.file_name());
            if rel == Path::new(".package-lock.json") {
                continue;
            }
            let path = root.join(&rel);
            let m = fs::symlink_metadata(&path)?;
            if !m.is_symlink() && m.permissions().mode() & 0o002 != 0 {
                return Err(refused(format!(
                    "others can write to {}, so it may not be what npm installed",
                    path.display()
                )));
            }
            let mut line = rel.as_os_str().as_bytes().to_vec();
            line.push(0);
            if m.is_dir() {
                line.extend_from_slice(b"dir");
                todo.push(rel);
            } else if m.is_symlink() {
                line.extend_from_slice(b"link\0");
                line.extend_from_slice(fs::read_link(&path)?.as_os_str().as_bytes());
            } else if m.is_file() {
                let exec = if m.permissions().mode() & 0o100 != 0 {
                    "x"
                } else {
                    "-"
                };
                line.extend_from_slice(format!("file\0{exec}\0").as_bytes());
                line.extend_from_slice(hex(&Sha256::digest(fs::read(&path)?)).as_bytes());
            } else {
                return Err(refused(format!(
                    "{} is neither a folder, a file nor a link",
                    path.display()
                )));
            }
            entries.push(line);
        }
    }
    entries.sort();
    let mut all = Sha256::new();
    for line in &entries {
        all.update(line);
        all.update(b"\n");
    }
    Ok(hex(&all.finalize()))
}

/// An installed srt of the pinned version.
#[derive(Clone, Debug)]
pub struct Srt {
    cli: PathBuf,
    package: PathBuf,
}

impl Srt {
    /// `bin` is srt's executable or a link to it (`node_modules/.bin/srt`). Refuses any
    /// package but [`PACKAGE`] at [`VERSION`], and on Linux one without its seccomp helper
    /// (srt would only warn and leave unix sockets open).
    pub fn at(bin: &Path) -> io::Result<Srt> {
        let cli = fs::canonicalize(bin)?;
        let package = cli
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| refused(format!("{} is not inside an srt package", cli.display())))?
            .to_owned();
        let meta: Value = serde_json::from_slice(&fs::read(package.join("package.json"))?)?;
        if meta["name"] != PACKAGE || meta["version"] != VERSION {
            return Err(refused(format!(
                "{} is {}@{}; IGris runs only {PACKAGE}@{VERSION}",
                package.display(),
                meta["name"],
                meta["version"]
            )));
        }
        if Os::current() == Os::Linux {
            let arch = match std::env::consts::ARCH {
                "x86_64" => "x64",
                "aarch64" => "arm64",
                other => return Err(refused(format!("srt has no seccomp helper for {other}"))),
            };
            let helper = package
                .join("vendor/seccomp")
                .join(arch)
                .join("apply-seccomp");
            if !helper.is_file() {
                return Err(refused(format!("{} is missing", helper.display())));
            }
        }
        Ok(Srt { cli, package })
    }

    pub fn vendor(&self) -> PathBuf {
        self.package.join("vendor")
    }

    /// Starts `srt --settings <settings> -- /usr/bin/env <private env> <program> <args>` in
    /// the worktree, in its own process group, with pipes only (a file-backed descriptor
    /// fails under Seatbelt). srt itself gets a cleared environment: `PATH` (to find node,
    /// bwrap, socat and rg), `HOME`, its `TMPDIR` in the task's `srt-tmp/` (its proxy
    /// sockets), and the secrets, each of which must be masked by the policy.
    pub fn spawn(
        &self,
        settings: &Path,
        policy: &Policy,
        program: &Path,
        args: &[OsString],
        secrets: &Secrets,
        grace: Duration,
    ) -> io::Result<Group> {
        self.spawn_with_env(settings, policy, &[], program, args, secrets, grace)
    }

    /// Like [`Srt::spawn`], and the child also gets `env`, the agent's own plain variables
    /// (never secrets). A name the sandbox sets itself (`HOME`, `PATH`, `GIT_DIR`, …), or one
    /// that is empty or holds `=`, is refused.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_env(
        &self,
        settings: &Path,
        policy: &Policy,
        env: &[(String, OsString)],
        program: &Path,
        args: &[OsString],
        secrets: &Secrets,
        grace: Duration,
    ) -> io::Result<Group> {
        let fixed = policy.child_env();
        if let Some((name, _)) = env
            .iter()
            .find(|(n, _)| n.is_empty() || n.contains('=') || fixed.iter().any(|(f, _)| f == n))
        {
            return Err(refused(format!("{name:?} can't be set for the agent")));
        }
        // `env` would read a program named `a=b` as a variable.
        if !program.is_absolute() || program.as_os_str().as_encoded_bytes().contains(&b'=') {
            return Err(refused(format!(
                "{} is not an absolute program path",
                program.display()
            )));
        }
        if let Some((name, _)) = secrets
            .0
            .iter()
            .find(|(n, _)| !policy.masked.iter().any(|m| &m.name == n))
        {
            return Err(refused(format!("{name} would reach the agent in clear")));
        }
        let mut cmd = Command::new(&self.cli);
        cmd.env_clear()
            .env("LANG", "C.UTF-8")
            .env("TERM", "dumb")
            .env("TMPDIR", policy.mailbox.join("srt-tmp"));
        // Only absolute folders: srt starts in the worktree, where an empty or relative entry
        // would find the repo's own `node` and run it outside the sandbox.
        if let Some(v) = absolute_path(std::env::var_os("PATH").as_deref()) {
            cmd.env("PATH", v);
        }
        if let Some(v) = std::env::var_os("HOME") {
            cmd.env("HOME", v);
        }
        for (name, value) in &secrets.0 {
            cmd.env(name, value.as_str());
        }
        cmd.arg("--settings")
            .arg(settings)
            .arg("--")
            .arg("/usr/bin/env");
        let fixed = fixed
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.into_os_string()));
        for (k, v) in fixed.chain(env.iter().cloned()) {
            let mut kv = OsString::from(format!("{k}="));
            kv.push(v);
            cmd.arg(kv);
        }
        cmd.arg(program)
            .args(args)
            .current_dir(&policy.worktree)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Group::spawn(cmd, grace)
    }
}

/// `path` as the kernel reaches it: `.` and `..` gone and every link that exists followed;
/// a missing tail stays as written.
fn resolved(path: &Path) -> io::Result<PathBuf> {
    fn names(p: &Path) -> impl Iterator<Item = OsString> + '_ {
        p.components().filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_owned()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
    }
    if !path.is_absolute() {
        return Err(refused(format!(
            "{} is not an absolute path",
            path.display()
        )));
    }
    let mut todo: VecDeque<OsString> = names(path).collect();
    let mut out = PathBuf::from("/");
    let mut links = 0;
    while let Some(name) = todo.pop_front() {
        if name == ".." {
            out.pop();
            continue;
        }
        let next = out.join(&name);
        if !fs::symlink_metadata(&next).is_ok_and(|m| m.file_type().is_symlink()) {
            out = next;
            continue;
        }
        links += 1;
        if links > 40 {
            return Err(refused(format!("{} loops through links", path.display())));
        }
        let target = fs::read_link(&next)?;
        if target.is_absolute() {
            out = PathBuf::from("/");
        }
        let rest = std::mem::take(&mut todo);
        todo.extend(names(&target));
        todo.extend(rest);
    }
    Ok(out)
}

/// Paths as srt's settings hold them. srt reads `*`, `?` and `[…]` as a pattern unless told not to.
fn strings(paths: &[&Path]) -> io::Result<Vec<Value>> {
    paths
        .iter()
        .map(|p| {
            let s = p
                .to_str()
                .ok_or_else(|| refused(format!("{} is not UTF-8", p.display())))?;
            Ok(if s.contains(['*', '?', '[', ']']) {
                json!({ "path": s, "literal": true })
            } else {
                json!(s)
            })
        })
        .collect()
}

fn refused(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}
