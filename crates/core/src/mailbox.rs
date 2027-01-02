//! The approval mailbox, host side (PLAN §3.3; D36, D66, D79, D80).
//!
//! `<runtime>/mailbox/<task>/{req,ans,srt-tmp}`, all 0700. Code inside the sandbox writes only
//! `req/`, so everything read from there is untrusted. A request is accepted only as
//! `<id>.json` with `id` matching `[A-Za-z0-9-]{1,64}` and naming itself, opened without
//! following links, a regular file with one link, at most [`REQUEST_MAX`] bytes. Each id is
//! answered once: an answer is a file in `ans/`, so it survives a restart. Nothing here ever
//! answers yes on its own; only [`Mailbox::answer`] for a request it has shown can.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use igris_contracts::{MailAnswer, MailRequest};
use igris_sandbox::paths::Root;
use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, openat, renameat};
use nix::sys::stat::{FileStat, Mode, SFlag, fchmod, fstat, fstatat, mkdirat};
use nix::unistd::{UnlinkatFlags, unlinkat};
use notify::Watcher;
use tokio::sync::{Notify, mpsc};

/// Largest request read. A tool call that writes a whole file carries the file, so this is
/// generous; anything bigger is denied unread.
pub const REQUEST_MAX: u64 = 4 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// A well-formed request, with the exact bytes read: these are shown and echoed back.
    Request { request: MailRequest, bytes: String },
    /// A request file with a valid id that can't be accepted; it has been answered no.
    Denied { id: String, why: String },
    /// A file in `req/` that isn't a request at all (bad name); nothing can be answered.
    Ignored { name: String, why: String },
}

pub struct Mailbox {
    dir: PathBuf,
    req: OwnedFd,
    ans: OwnedFd,
    /// Shown and not yet answered, with the bytes shown.
    shown: HashMap<String, String>,
    reported: HashSet<Vec<u8>>,
    closed: bool,
}

impl Mailbox {
    /// The task's mailbox, emptied: a new run never meets an old request or answer (D80).
    pub fn create(runtime: &Path, task: &str) -> io::Result<Mailbox> {
        remove(runtime, task)?;
        Mailbox::open(runtime, task)
    }

    /// The task's mailbox as it is, after a core restart: answered ids stay answered.
    pub fn open(runtime: &Path, task: &str) -> io::Result<Mailbox> {
        check_task(task)?;
        let mailbox = private_dir(&open_dir(runtime)?, "mailbox")?;
        let dir = private_dir(&mailbox, task)?;
        let req = private_dir(&dir, "req")?;
        let ans = private_dir(&dir, "ans")?;
        private_dir(&dir, "srt-tmp")?;
        Ok(Mailbox {
            dir: runtime.join("mailbox").join(task),
            req,
            ans,
            shown: HashMap::new(),
            reported: HashSet::new(),
            closed: false,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// New requests since the last scan. Safe to call on every notification: a request is
    /// returned once, and a file changed after it was shown is not shown again.
    pub fn scan(&mut self) -> io::Result<Vec<Incoming>> {
        if self.closed {
            return Ok(vec![]);
        }
        let mut names: Vec<Vec<u8>> = Dir::openat(&self.req, ".", dir_flags(), Mode::empty())?
            .iter()
            .map(|e| e.map(|e| e.file_name().to_bytes().to_vec()))
            .collect::<Result<_, _>>()?;
        names.sort();
        let mut out = vec![];
        for name in names {
            if name == b"." || name == b".." || name.ends_with(b".tmp") {
                continue;
            }
            let Some(id) = request_id(&name) else {
                if self.reported.insert(name.clone()) {
                    out.push(Incoming::Ignored {
                        name: String::from_utf8_lossy(&name).into_owned(),
                        why: "not named <id>.json with an id of 1 to 64 letters, digits or -"
                            .into(),
                    });
                }
                continue;
            };
            if self.shown.contains_key(id) || self.answered(id) {
                continue;
            }
            match self.read(OsStr::from_bytes(&name)) {
                Got::Gone | Got::Partial => {}
                Got::Refused(why) => out.push(self.deny(id, why)?),
                Got::Whole(bytes) => match serde_json::from_str::<MailRequest>(&bytes) {
                    // Half written in place (the shim renames, so this is someone else):
                    // wait for the rest, never answer it.
                    Err(_) => {}
                    Ok(r) if r.id != id => {
                        out.push(self.deny(id, "it names another request id".into())?)
                    }
                    Ok(request) => {
                        self.shown.insert(id.to_owned(), bytes.clone());
                        out.push(Incoming::Request { request, bytes });
                    }
                },
            }
        }
        Ok(out)
    }

    /// Answers a request this mailbox has shown, echoing the bytes shown. `false` if it was
    /// never shown, is already answered, or the mailbox is closed: an id is answered once.
    pub fn answer(&mut self, id: &str, allow: bool, message: Option<String>) -> io::Result<bool> {
        if self.closed || self.answered(id) {
            return Ok(false);
        }
        let Some(bytes) = self.shown.remove(id) else {
            return Ok(false);
        };
        self.write_answer(id, bytes, allow, message)?;
        Ok(true)
    }

    /// Starts watching `req/`: notifications, plus a scan every `poll` in case one is missed
    /// or the system gives no watch (an editor can use up the user's). Needs a running tokio runtime. Dropping the [`Watch`] stops it and answers nothing.
    pub fn watch(self, poll: Duration) -> Watch {
        let wake = Arc::new(Notify::new());
        let notified = wake.clone();
        // Not on opens, which the default reports too: a scan opens `req/` and would wake itself.
        let kinds = notify::Config::default().with_event_kinds(notify::EventKindMask::CORE);
        let wake_up = move |_: notify::Result<notify::Event>| notified.notify_one();
        let req = self.dir.join("req");
        let watcher = notify::RecommendedWatcher::new(wake_up, kinds).and_then(|mut w| {
            w.watch(&req, notify::RecursiveMode::NonRecursive)?;
            Ok(w)
        });
        let mailbox = Arc::new(Mutex::new(self));
        let (tx, incoming) = mpsc::channel(64);
        let mb = mailbox.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok(items) = lock(&mb).scan() else { return };
                for item in items {
                    if tx.send(item).await.is_err() {
                        return;
                    }
                }
                tokio::select! {
                    () = wake.notified() => {}
                    () = tokio::time::sleep(poll) => {}
                }
            }
        });
        Watch {
            incoming,
            mailbox,
            task,
            _watcher: watcher.ok(),
        }
    }

    fn read(&self, name: &OsStr) -> Got {
        // O_NONBLOCK: a FIFO planted here must not hang the core.
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
        let fd = match openat(&self.req, name, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::ENOENT) => return Got::Gone,
            Err(Errno::ELOOP) => return Got::Refused("it is a link".into()),
            Err(e) => return Got::Refused(format!("it can't be opened ({e})")),
        };
        let st = match fstat(&fd) {
            Ok(st) => st,
            Err(e) => return Got::Refused(format!("it can't be checked ({e})")),
        };
        if let Some(why) = refuse(&st) {
            return Got::Refused(why);
        }
        let mut bytes = vec![];
        if File::from(fd)
            .take(REQUEST_MAX + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return Got::Partial;
        }
        if bytes.len() as u64 > REQUEST_MAX {
            return Got::Refused(too_large());
        }
        String::from_utf8(bytes).map_or(Got::Partial, Got::Whole)
    }

    fn deny(&mut self, id: &str, why: String) -> io::Result<Incoming> {
        let message = format!("IGris refused this request: {why}.");
        // The bytes are never echoed: they may be a link's target or never read.
        self.write_answer(id, String::new(), false, Some(message))?;
        Ok(Incoming::Denied { id: id.into(), why })
    }

    fn answered(&self, id: &str) -> bool {
        fstatat(
            &self.ans,
            answer_name(id).as_str(),
            AtFlags::AT_SYMLINK_NOFOLLOW,
        )
        .is_ok()
    }

    /// The answer to a request this mailbox has shown.
    fn write_answer(
        &self,
        id: &str,
        request_bytes: String,
        allow: bool,
        message: Option<String>,
    ) -> io::Result<()> {
        let body = serde_json::to_vec(&MailAnswer {
            id: id.into(),
            request_bytes,
            allow,
            message,
        })
        .map_err(io::Error::other)?;
        put(&self.ans, &answer_name(id), &body)
    }
}

/// tmp, fsync, rename (PLAN §3.3), beneath the `ans/` descriptor, never through a link.
fn put(ans: &OwnedFd, name: &str, body: &[u8]) -> io::Result<()> {
    let tmp = format!("{name}.tmp");
    match unlinkat(ans, tmp.as_str(), UnlinkatFlags::NoRemoveDir) {
        Ok(()) | Err(Errno::ENOENT) => {}
        Err(e) => return Err(e.into()),
    }
    let flags =
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mode = Mode::from_bits_truncate(0o600);
    let mut f = File::from(openat(ans, tmp.as_str(), flags, mode)?);
    f.write_all(body)?;
    f.sync_all()?;
    Ok(renameat(ans, tmp.as_str(), ans, name)?)
}

/// Removes the task's mailbox with all that is in it, if there is one.
pub fn remove(runtime: &Path, task: &str) -> io::Result<()> {
    check_task(task)?;
    drop(private_dir(&open_dir(runtime)?, "mailbox")?);
    match Root::open(&runtime.join("mailbox"))?.remove_dir_all(Path::new(task)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Puts a file beside the task's answers, where its agent can read it and not change it. The
/// name is IGris's own and never ends in `.json`, so it can't pass for an answer.
pub fn share(runtime: &Path, task: &str, name: &str, body: &[u8]) -> io::Result<PathBuf> {
    let mailbox = Mailbox::open(runtime, task)?;
    put(&mailbox.ans, name, body)?;
    Ok(mailbox.dir().join("ans").join(name))
}

/// A running watch of one task's mailbox.
pub struct Watch {
    pub incoming: mpsc::Receiver<Incoming>,
    mailbox: Arc<Mutex<Mailbox>>,
    task: tokio::task::JoinHandle<()>,
    _watcher: Option<notify::RecommendedWatcher>,
}

impl Watch {
    pub fn answer(&self, id: &str, allow: bool, message: Option<String>) -> io::Result<bool> {
        lock(&self.mailbox).answer(id, allow, message)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // Under the lock: a scan already running finishes first, and none writes after.
        lock(&self.mailbox).closed = true;
        self.task.abort();
    }
}

enum Got {
    Gone,
    Partial,
    Refused(String),
    Whole(String),
}

fn refuse(st: &FileStat) -> Option<String> {
    if SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT != SFlag::S_IFREG {
        Some("it is not a regular file".into())
    } else if st.st_nlink != 1 {
        Some("it has more than one link".into())
    } else if st.st_size as u64 > REQUEST_MAX {
        Some(too_large())
    } else {
        None
    }
}

fn too_large() -> String {
    format!("it is too large (over {REQUEST_MAX} bytes)")
}

fn lock(m: &Mutex<Mailbox>) -> MutexGuard<'_, Mailbox> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn valid_id(s: &[u8]) -> bool {
    (1..=64).contains(&s.len()) && s.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

fn request_id(name: &[u8]) -> Option<&str> {
    let id = name.strip_suffix(b".json")?;
    valid_id(id).then(|| std::str::from_utf8(id).ok())?
}

fn answer_name(id: &str) -> String {
    format!("{id}.json")
}

fn check_task(task: &str) -> io::Result<()> {
    if valid_id(task.as_bytes()) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{task:?} is not a task id"),
        ))
    }
}

fn dir_flags() -> OFlag {
    OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC
}

fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    Ok(nix::fcntl::open(path, dir_flags(), Mode::empty())?)
}

/// `name` beneath `parent` as a real folder (never a link), owner-only.
fn private_dir(parent: &OwnedFd, name: &str) -> io::Result<OwnedFd> {
    match mkdirat(parent, name, Mode::S_IRWXU) {
        Ok(()) | Err(Errno::EEXIST) => {}
        Err(e) => return Err(e.into()),
    }
    let fd = openat(parent, name, dir_flags() | OFlag::O_NOFOLLOW, Mode::empty())?;
    if fstat(&fd)?.st_mode & 0o077 != 0 {
        fchmod(&fd, Mode::S_IRWXU)?;
    }
    Ok(fd)
}
