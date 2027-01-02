//! The approval mailbox, host side: what the core accepts from `req/` and how it answers in `ans/`.
//! Everything in `req/` is written by code inside the sandbox, so every test here is an attack
//! or a malformed write that must never turn into an allow.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use igris_contracts::{MailAnswer, MailRequest};
use igris_core::mailbox::{Incoming, Mailbox, REQUEST_MAX};

fn request(id: &str) -> String {
    serde_json::to_string(&MailRequest {
        id: id.into(),
        ask: Default::default(),
        tool_name: "Bash".into(),
        input: serde_json::json!({"command": "ls"}),
        created_at: "2026-12-19T00:00:00.000Z".into(),
    })
    .unwrap()
}

/// What the shim does: write `<id>.json.tmp`, then rename it into place.
fn put(mb: &Mailbox, name: &str, body: &str) {
    let req = mb.dir().join("req");
    let tmp = req.join(format!("{name}.tmp"));
    fs::write(&tmp, body).unwrap();
    fs::rename(&tmp, req.join(name)).unwrap();
}

fn answer_file(mb: &Mailbox, id: &str) -> Option<MailAnswer> {
    let bytes = fs::read(mb.dir().join("ans").join(format!("{id}.json"))).ok()?;
    Some(serde_json::from_slice(&bytes).unwrap())
}

fn requests(items: &[Incoming]) -> Vec<(String, String)> {
    items
        .iter()
        .filter_map(|i| match i {
            Incoming::Request { request, bytes } => Some((request.id.clone(), bytes.clone())),
            _ => None,
        })
        .collect()
}

fn denied(items: &[Incoming]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            Incoming::Denied { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn ignored(items: &[Incoming]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            Incoming::Ignored { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

fn mode(p: &Path) -> u32 {
    fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn folders_are_private_and_cleared_at_task_start() {
    let rt = tempfile::tempdir().unwrap();
    let mb = Mailbox::create(rt.path(), "task-a1b2").unwrap();
    assert_eq!(mb.dir(), rt.path().join("mailbox/task-a1b2"));
    for sub in ["", "req", "ans", "srt-tmp"] {
        assert_eq!(mode(&mb.dir().join(sub)), 0o700, "{sub}");
    }
    put(&mb, "old.json", &request("old"));
    fs::write(mb.dir().join("ans/old.json"), "{}").unwrap();
    drop(mb);

    // D80: a new run of the task starts with empty folders, so nothing stale is met.
    let mb = Mailbox::create(rt.path(), "task-a1b2").unwrap();
    assert_eq!(fs::read_dir(mb.dir().join("req")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(mb.dir().join("ans")).unwrap().count(), 0);
}

#[test]
fn a_task_name_that_is_not_one_folder_is_refused() {
    let rt = tempfile::tempdir().unwrap();
    for bad in ["", "../x", "a/b", ".", "..", &"a".repeat(65)] {
        assert!(Mailbox::create(rt.path(), bad).is_err(), "{bad:?}");
    }
    assert!(!rt.path().join("x").exists());
}

#[test]
fn a_request_is_shown_once_and_answered_once_with_its_exact_bytes() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    let body = request("r1");
    put(&mb, "r1.json", &body);

    let got = mb.scan().unwrap();
    assert_eq!(requests(&got), vec![("r1".into(), body.clone())]);
    // A second notification for the same file is not a second request.
    assert!(mb.scan().unwrap().is_empty());

    assert!(mb.answer("r1", true, None).unwrap());
    let ans = answer_file(&mb, "r1").unwrap();
    assert_eq!(
        ans,
        MailAnswer {
            id: "r1".into(),
            request_bytes: body,
            allow: true,
            message: None
        }
    );
    assert_eq!(mode(&mb.dir().join("ans/r1.json")), 0o600);
    assert!(!mb.dir().join("ans/r1.json.tmp").exists());

    // Each id is answered once: a second answer changes nothing.
    assert!(!mb.answer("r1", false, Some("no".into())).unwrap());
    assert!(answer_file(&mb, "r1").unwrap().allow);
}

#[test]
fn a_replayed_request_gets_nothing() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    put(&mb, "r1.json", &request("r1"));
    mb.scan().unwrap();
    mb.answer("r1", false, Some("denied".into())).unwrap();

    // Written again after its answer: not shown, not answered again.
    put(&mb, "r1.json", &request("r1"));
    assert!(mb.scan().unwrap().is_empty());
    assert!(!mb.answer("r1", true, None).unwrap());
    assert!(!answer_file(&mb, "r1").unwrap().allow);
}

#[test]
fn a_request_swapped_after_it_was_shown_keeps_the_shown_bytes() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    let shown = request("r1");
    put(&mb, "r1.json", &shown);
    assert_eq!(requests(&mb.scan().unwrap()).len(), 1);

    let mut swapped: MailRequest = serde_json::from_str(&shown).unwrap();
    swapped.input = serde_json::json!({"command": "rm -rf ~"});
    put(&mb, "r1.json", &serde_json::to_string(&swapped).unwrap());
    assert!(mb.scan().unwrap().is_empty(), "no second card for a swap");

    mb.answer("r1", true, None).unwrap();
    // The shim compares this with what it wrote, so a swap ends in a deny there.
    assert_eq!(answer_file(&mb, "r1").unwrap().request_bytes, shown);
}

#[test]
fn an_id_that_was_never_shown_cannot_be_answered() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    assert!(!mb.answer("ghost", true, None).unwrap());
    assert!(answer_file(&mb, "ghost").is_none());
    // Even if the file is there, it must have been read and shown first.
    put(&mb, "r2.json", &request("r2"));
    assert!(!mb.answer("r2", true, None).unwrap());
    assert!(answer_file(&mb, "r2").is_none());
}

#[test]
fn a_request_naming_another_id_is_denied() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    put(&mb, "r1.json", &request("r9"));
    let got = mb.scan().unwrap();
    assert!(requests(&got).is_empty());
    assert_eq!(denied(&got), vec!["r1".to_string()]);
    assert!(!answer_file(&mb, "r1").unwrap().allow);
    assert!(answer_file(&mb, "r9").is_none());
}

#[test]
fn bad_ids_are_ignored_and_reported_once() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    let long = format!("{}.json", "a".repeat(65));
    for name in [
        "bad id.json",
        "a.b.json",
        "x.txt",
        ".json",
        "é.json",
        long.as_str(),
    ] {
        put(&mb, name, &request("x"));
    }
    let got = mb.scan().unwrap();
    assert!(requests(&got).is_empty());
    assert!(denied(&got).is_empty());
    assert_eq!(ignored(&got).len(), 6, "{got:?}");
    assert!(mb.scan().unwrap().is_empty(), "reported once");
    assert_eq!(fs::read_dir(mb.dir().join("ans")).unwrap().count(), 0);
}

#[test]
fn a_symlinked_request_is_denied_and_its_target_never_read() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    let secret = rt.path().join("secret.json");
    fs::write(&secret, request("s1")).unwrap();
    symlink(&secret, mb.dir().join("req/s1.json")).unwrap();

    let got = mb.scan().unwrap();
    assert!(requests(&got).is_empty());
    assert_eq!(denied(&got), vec!["s1".to_string()]);
    let ans = answer_file(&mb, "s1").unwrap();
    assert!(!ans.allow);
    assert_eq!(ans.request_bytes, "", "the target's bytes never leave");
}

#[test]
fn a_hard_linked_request_is_denied() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    let other = mb.dir().join("srt-tmp/h1.json");
    fs::write(&other, request("h1")).unwrap();
    fs::hard_link(&other, mb.dir().join("req/h1.json")).unwrap();

    let got = mb.scan().unwrap();
    assert!(requests(&got).is_empty());
    assert_eq!(denied(&got), vec!["h1".to_string()]);
    assert!(!answer_file(&mb, "h1").unwrap().allow);
}

#[test]
fn a_fifo_or_folder_is_denied_without_hanging() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    nix::unistd::mkfifo(
        &mb.dir().join("req/f1.json"),
        nix::sys::stat::Mode::from_bits_truncate(0o600),
    )
    .unwrap();
    fs::create_dir(mb.dir().join("req/d1.json")).unwrap();
    let mut got = denied(&mb.scan().unwrap());
    got.sort();
    assert_eq!(got, vec!["d1".to_string(), "f1".to_string()]);
}

#[test]
fn a_partial_request_waits_until_it_is_whole() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    let body = request("p1");
    // `.tmp` files are the shim's work in progress: never looked at.
    fs::write(mb.dir().join("req/p1.json.tmp"), &body[..5]).unwrap();
    assert!(mb.scan().unwrap().is_empty());
    // Written in place without the rename: half a request is not an answerable one.
    fs::write(mb.dir().join("req/p1.json"), &body[..body.len() / 2]).unwrap();
    assert!(mb.scan().unwrap().is_empty());
    assert!(answer_file(&mb, "p1").is_none());

    fs::write(mb.dir().join("req/p1.json"), &body).unwrap();
    assert_eq!(requests(&mb.scan().unwrap()), vec![("p1".into(), body)]);
}

#[test]
fn an_oversized_request_is_denied_without_reading_it() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    let f = fs::File::create(mb.dir().join("req/big.json")).unwrap();
    f.set_len(REQUEST_MAX + 1).unwrap();
    let got = mb.scan().unwrap();
    assert_eq!(denied(&got), vec!["big".to_string()]);
    let ans = answer_file(&mb, "big").unwrap();
    assert!(!ans.allow);
    assert!(ans.message.unwrap().contains("too large"));
}

#[test]
fn two_tasks_never_cross() {
    let rt = tempfile::tempdir().unwrap();
    let mut a = Mailbox::create(rt.path(), "task-a").unwrap();
    let mut b = Mailbox::create(rt.path(), "task-b").unwrap();
    put(&a, "x1.json", &request("x1"));
    put(&b, "y1.json", &request("y1"));

    assert_eq!(requests(&a.scan().unwrap())[0].0, "x1");
    assert_eq!(requests(&b.scan().unwrap())[0].0, "y1");
    assert!(
        !a.answer("y1", true, None).unwrap(),
        "A can't answer B's request"
    );
    assert!(
        !b.answer("x1", true, None).unwrap(),
        "B can't answer A's request"
    );
    assert!(answer_file(&a, "y1").is_none() && answer_file(&b, "x1").is_none());

    assert!(a.answer("x1", true, None).unwrap());
    assert!(answer_file(&b, "x1").is_none());
    assert!(answer_file(&b, "y1").is_none());
}

#[test]
fn after_a_restart_nothing_is_answered_twice() {
    let rt = tempfile::tempdir().unwrap();
    let mut mb = Mailbox::create(rt.path(), "t1").unwrap();
    put(&mb, "done.json", &request("done"));
    put(&mb, "open.json", &request("open"));
    mb.scan().unwrap();
    mb.answer("done", false, Some("no".into())).unwrap();
    drop(mb);

    // The core comes back and reopens the folder as it is.
    let mut mb = Mailbox::open(rt.path(), "t1").unwrap();
    let got = mb.scan().unwrap();
    assert_eq!(
        requests(&got).into_iter().map(|r| r.0).collect::<Vec<_>>(),
        vec!["open".to_string()],
        "the answered one is not shown again"
    );
    assert!(!mb.answer("done", true, None).unwrap());
    assert!(!answer_file(&mb, "done").unwrap().allow);
}

#[tokio::test]
async fn the_watcher_delivers_requests_and_answers_through_its_handle() {
    let rt = tempfile::tempdir().unwrap();
    let mb = Mailbox::create(rt.path(), "t1").unwrap();
    let dir = mb.dir().to_owned();
    let mut w = mb.watch(Duration::from_millis(50));

    let body = request("w1");
    let req = dir.join("req");
    fs::write(req.join("w1.json.tmp"), &body).unwrap();
    fs::rename(req.join("w1.json.tmp"), req.join("w1.json")).unwrap();

    let got = tokio::time::timeout(Duration::from_secs(5), w.incoming.recv())
        .await
        .expect("a request within 5 s")
        .unwrap();
    assert!(matches!(&got, Incoming::Request { request, .. } if request.id == "w1"));
    // No duplicate from the poll or a second notification.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), w.incoming.recv())
            .await
            .is_err()
    );
    assert!(w.answer("w1", true, None).unwrap());
    let ans: MailAnswer =
        serde_json::from_slice(&fs::read(dir.join("ans/w1.json")).unwrap()).unwrap();
    assert!(ans.allow);
}

/// An editor can use up the user's file watches (`fs.inotify.max_user_watches`).
#[tokio::test]
async fn requests_still_arrive_when_the_system_gives_no_file_watch() {
    let rt = tempfile::tempdir().unwrap();
    let mb = Mailbox::create(rt.path(), "t1").unwrap();
    // A path that is gone can't be watched, while the mailbox keeps its open folders.
    let moved = rt.path().join("moved");
    fs::rename(mb.dir(), &moved).unwrap();
    let mut w = mb.watch(Duration::from_millis(50));
    fs::write(moved.join("req/w1.json"), request("w1")).unwrap();
    let got = tokio::time::timeout(Duration::from_secs(5), w.incoming.recv())
        .await
        .expect("a request within 5 s")
        .unwrap();
    assert!(matches!(&got, Incoming::Request { request, .. } if request.id == "w1"));
}

#[tokio::test]
async fn a_cancelled_watcher_never_answers() {
    let rt = tempfile::tempdir().unwrap();
    let mb = Mailbox::create(rt.path(), "t1").unwrap();
    let dir = mb.dir().to_owned();
    let mut w = mb.watch(Duration::from_millis(20));
    fs::write(dir.join("req/c1.json"), request("c1")).unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), w.incoming.recv()).await;
    drop(w);

    // Requests left open, and new ones (even malformed), get no file in ans/: no answer is no.
    fs::write(dir.join("req/c2.json"), request("c2")).unwrap();
    fs::write(dir.join("req/c3.json"), request("other")).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fs::read_dir(dir.join("ans")).unwrap().count(), 0);
}

/// A scan opens `req/`; if that woke the watch, an idle task would scan without a pause.
#[tokio::test]
async fn an_idle_watch_rests_between_polls() {
    use notify::Watcher;
    let rt = tempfile::tempdir().unwrap();
    let mb = Mailbox::create(rt.path(), "t1").unwrap();
    let req = mb.dir().join("req");
    let opens = Arc::new(AtomicUsize::new(0));
    let seen = opens.clone();
    let mut outside = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
        if e.is_ok_and(|e| e.kind.is_access()) {
            seen.fetch_add(1, Ordering::Relaxed);
        }
    })
    .unwrap();
    outside
        .watch(&req, notify::RecursiveMode::NonRecursive)
        .unwrap();
    let mut w = mb.watch(Duration::from_secs(60));
    // A request makes it scan; after that nothing happens.
    fs::write(req.join("i1.json"), request("i1")).unwrap();
    tokio::time::timeout(Duration::from_secs(5), w.incoming.recv())
        .await
        .expect("a request within 5 s")
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = opens.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let idle = opens.load(Ordering::Relaxed) - before;
    assert_eq!(idle, 0, "an idle mailbox was opened {idle} times");
}
