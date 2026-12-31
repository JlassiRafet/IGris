//! `igris mcp-approve` inside the real srt, under the task's own policy, with the core's
//! mailbox watcher on the host: the round trip an agent's permission request makes. Needs the
//! pinned srt (`npm ci --ignore-scripts` in `crates/sandbox/srt`); without it this skips
//! locally and fails under `CI`. Under Ubuntu's AppArmor user-namespace limit srt can't run
//! and this skips (the sandbox tests check srt refuses there).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use igris_contracts::{MailAnswer, Secrets};
use igris_core::mailbox::{Incoming, Mailbox};
use igris_sandbox::paths::Root;
use igris_sandbox::process::Group;
use igris_sandbox::srt::{self, Os, Policy, Srt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::time::timeout;

const TASK: &str = "t1-abcd";
const LONG: Duration = Duration::from_secs(30);
/// The watcher's fallback scan; longer than any wait here, so only its notifications count.
const NO_POLL: Duration = Duration::from_secs(3600);

fn installed() -> Option<Srt> {
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sandbox/srt/node_modules/.bin/srt");
    if !bin.exists() {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must install the pinned srt: npm ci --ignore-scripts in crates/sandbox/srt"
        );
        eprintln!("skipped: the pinned srt is not installed (npm ci in crates/sandbox/srt)");
        return None;
    }
    if std::env::var_os("IGRIS_TEST_SANDBOX").is_none()
        && fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
            .is_ok_and(|v| v.trim() == "1")
    {
        eprintln!("skipped: AppArmor limits user namespaces here, so srt can't run");
        return None;
    }
    Some(Srt::at(&bin).unwrap())
}

struct Sandboxed {
    _dir: TempDir,
    group: Group,
    stdin: ChildStdin,
    out: Lines<BufReader<ChildStdout>>,
    /// srt's and the shim's, shown when the shim stops answering.
    err: ChildStderr,
    mailbox: PathBuf,
    next: u64,
}

impl Sandboxed {
    /// The task's folders, its mailbox (emptied) and the shim running inside srt.
    async fn start(s: &Srt) -> (Sandboxed, Mailbox) {
        // srt's proxy sockets live in the mailbox's `srt-tmp/`, and a socket path has at most
        // 104 bytes on macOS: macOS's per-user temp folder is too deep for that.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        for d in ["runtime", "wt", "home"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        srt::prepare_home(&Root::open(&root.join("home")).unwrap()).unwrap();
        let mailbox = Mailbox::create(&root.join("runtime"), TASK).unwrap();
        let bin = PathBuf::from(env!("CARGO_BIN_EXE_igris"))
            .canonicalize()
            .unwrap();
        let policy = Policy {
            os: Os::current(),
            worktree: root.join("wt"),
            home: root.join("home"),
            mailbox: mailbox.dir().to_owned(),
            srt_vendor: s.vendor(),
            read: vec![bin.clone()],
            deny_write: vec![],
            hosts: vec![],
            path: vec![],
            masked: vec![],
        };
        let settings = policy
            .write_settings(&Root::open(&root).unwrap(), "srt.json")
            .unwrap();
        let args: Vec<OsString> = vec![
            "mcp-approve".into(),
            "--mailbox".into(),
            mailbox.dir().into(),
        ];
        let mut group = s
            .spawn(
                &settings,
                &policy,
                &bin,
                &args,
                &Secrets::default(),
                Duration::from_millis(500),
            )
            .unwrap();
        let stdin = group.child().stdin.take().unwrap();
        let out = BufReader::new(group.child().stdout.take().unwrap()).lines();
        let err = group.child().stderr.take().unwrap();
        let mut sb = Sandboxed {
            _dir: dir,
            group,
            stdin,
            out,
            err,
            mailbox: mailbox.dir().to_owned(),
            next: 1,
        };
        let init = sb
            .call(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "test", "version": "0"},
                }),
            )
            .await;
        assert!(
            init["result"]["capabilities"]["tools"].is_object(),
            "{init}"
        );
        sb.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        (sb, mailbox)
    }

    async fn send(&mut self, msg: Value) {
        let mut line = msg.to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    async fn reply(&mut self, id: u64) -> Value {
        loop {
            let line = timeout(LONG, self.out.next_line())
                .await
                .expect("no reply in time")
                .unwrap();
            let Some(line) = line else {
                let mut err = String::new();
                let _ = timeout(Duration::from_secs(5), self.err.read_to_string(&mut err)).await;
                panic!("the shim closed stdout; stderr:\n{err}");
            };
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        self.reply(id).await
    }

    async fn approve(&mut self, command: &str) -> u64 {
        self.request(
            "tools/call",
            json!({"name": "approve", "arguments": {"tool_name": "Bash", "input": {"command": command}}}),
        )
        .await
    }
}

fn decision(reply: &Value) -> Value {
    let content = reply["result"]["content"].as_array().expect("content");
    assert_eq!(content.len(), 1, "{reply}");
    serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap()
}

async fn next_request(incoming: &mut tokio::sync::mpsc::Receiver<Incoming>) -> (String, String) {
    match timeout(LONG, incoming.recv()).await {
        Ok(Some(Incoming::Request { request, bytes })) => (request.id, bytes),
        other => panic!("expected a request from the watcher, got {other:?}"),
    }
}

#[tokio::test]
async fn a_request_from_inside_srt_round_trips_through_the_watcher() {
    let Some(s) = installed() else { return };
    let (mut sb, mailbox) = Sandboxed::start(&s).await;
    let mut watch = mailbox.watch(NO_POLL).unwrap();

    // Allow: written inside, seen by the host's watcher, answered, allowed inside.
    let call = sb.approve("ls").await;
    let (id, bytes) = next_request(&mut watch.incoming).await;
    assert!(bytes.contains("\"ls\""), "{bytes}");
    assert!(watch.answer(&id, true, None).unwrap());
    assert_eq!(
        decision(&sb.reply(call).await),
        json!({"behavior": "allow"})
    );

    // Deny, with the core's message.
    let call = sb.approve("rm -rf x").await;
    let (id, _) = next_request(&mut watch.incoming).await;
    assert!(watch.answer(&id, false, Some("Not now".into())).unwrap());
    assert_eq!(
        decision(&sb.reply(call).await),
        json!({"behavior": "deny", "message": "Not now"})
    );

    // A swapped answer (another request's bytes) is denied inside.
    let call = sb.approve("cat a").await;
    let (id, bytes) = next_request(&mut watch.incoming).await;
    let answer = MailAnswer {
        id: id.clone(),
        request_bytes: bytes.replace("\"cat a\"", "\"cat b\""),
        allow: true,
        message: None,
    };
    let ans = sb.mailbox.join("ans");
    fs::write(
        ans.join(format!("{id}.json.tmp")),
        serde_json::to_vec(&answer).unwrap(),
    )
    .unwrap();
    fs::rename(
        ans.join(format!("{id}.json.tmp")),
        ans.join(format!("{id}.json")),
    )
    .unwrap();
    let d = decision(&sb.reply(call).await);
    assert_eq!(d["behavior"], "deny", "{d}");

    // No answer: still waiting, and the shim is still running.
    let call = sb.approve("make").await;
    let (id, _) = next_request(&mut watch.incoming).await;
    assert!(
        timeout(Duration::from_secs(3), sb.out.next_line())
            .await
            .is_err(),
        "the shim replied without an answer"
    );
    assert!(
        sb.group.child().try_wait().unwrap().is_none(),
        "the shim exited"
    );
    assert!(watch.answer(&id, true, None).unwrap());
    assert_eq!(
        decision(&sb.reply(call).await),
        json!({"behavior": "allow"})
    );

    drop(sb.stdin);
    sb.group.stop().await.unwrap();
}
