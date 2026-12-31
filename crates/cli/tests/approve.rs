//! `igris mcp-approve`: the MCP stdio server Claude asks for permission. Each call writes one
//! request into the task's mailbox, waits for the core's answer, and replies in the shape
//! Claude's permission prompt tool needs. The core side here is the real `core::mailbox`.

use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use igris_contracts::{MailAnswer, MailAsk, MailRequest};
use igris_core::mailbox::{Incoming, Mailbox};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{sleep, timeout};

const TASK: &str = "t1-abcd";
const LONG: Duration = Duration::from_secs(20);

struct Shim {
    _dir: TempDir,
    mailbox: Mailbox,
    child: Child,
    stdin: ChildStdin,
    out: Lines<BufReader<ChildStdout>>,
    next: u64,
    /// Replies read while waiting for another one.
    early: Vec<Value>,
}

impl Shim {
    /// Starts the shim on a fresh task mailbox and completes the MCP handshake.
    async fn start() -> Shim {
        Shim::start_with(&[]).await
    }

    async fn start_with(flags: &[&str]) -> Shim {
        let dir = tempfile::tempdir().unwrap();
        let mailbox = Mailbox::create(dir.path(), TASK).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_igris"))
            .args(["mcp-approve", "--mailbox"])
            .arg(mailbox.dir())
            .args(flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut s = Shim {
            _dir: dir,
            mailbox,
            child,
            stdin,
            out,
            next: 1,
            early: Vec::new(),
        };
        let init = s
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
        s.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        s
    }

    fn req_dir(&self) -> PathBuf {
        self.mailbox.dir().join("req")
    }

    async fn send(&mut self, msg: Value) {
        let mut line = msg.to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    /// Sends a request and returns its id without waiting for the reply.
    async fn request(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    async fn reply(&mut self, id: u64) -> Value {
        if let Some(i) = self.early.iter().position(|v| v["id"] == id) {
            return self.early.remove(i);
        }
        loop {
            let line = timeout(LONG, self.out.next_line())
                .await
                .expect("no reply in time")
                .unwrap()
                .expect("the shim closed stdout");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v;
            }
            self.early.push(v);
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        self.reply(id).await
    }

    async fn approve(&mut self, tool: &str, input: Value) -> u64 {
        self.request(
            "tools/call",
            json!({"name": "approve", "arguments": {"tool_name": tool, "input": input, "tool_use_id": "toolu_1"}}),
        )
        .await
    }

    /// Waits until the core's mailbox shows the shim's request.
    async fn shown(&mut self) -> (MailRequest, String) {
        for _ in 0..400 {
            match self.mailbox.scan().unwrap().into_iter().next() {
                Some(Incoming::Request { request, bytes }) => return (request, bytes),
                Some(other) => panic!("unexpected {other:?}"),
                None => {}
            }
            sleep(Duration::from_millis(25)).await;
        }
        panic!("no request reached the mailbox");
    }
}

/// The one text block of a tool result, parsed; fails on any other shape.
fn decision(reply: &Value) -> Value {
    let r = &reply["result"];
    assert!(r.get("structuredContent").is_none(), "{reply}");
    assert_ne!(r["isError"], true, "{reply}");
    let content = r["content"].as_array().expect("content");
    assert_eq!(content.len(), 1, "{reply}");
    assert_eq!(content[0]["type"], "text", "{reply}");
    serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn it_offers_one_approve_tool_without_an_output_schema() {
    let mut s = Shim::start().await;
    let list = s.call("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1, "{list}");
    assert_eq!(tools[0]["name"], "approve");
    assert!(tools[0].get("outputSchema").is_none(), "{list}");
    let props = &tools[0]["inputSchema"]["properties"];
    assert!(
        props["tool_name"].is_object() && props["input"].is_object(),
        "{list}"
    );
}

#[tokio::test]
async fn an_allow_from_the_core_allows_with_the_exact_request_it_showed() {
    let mut s = Shim::start().await;
    let call = s.approve("Bash", json!({"command": "ls -la"})).await;
    let (request, bytes) = s.shown().await;
    assert_eq!(request.tool_name, "Bash");
    assert_eq!(request.input, json!({"command": "ls -la"}));
    let req: MailRequest = serde_json::from_str(&bytes).unwrap();
    assert_eq!(req, request);
    // The id is random: 16 or more hex digits, and nothing but the request is left in req/.
    assert!(request.id.len() >= 16 && request.id.chars().all(|c| c.is_ascii_hexdigit()));
    let names: Vec<String> = fs::read_dir(s.req_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, vec![format!("{}.json", request.id)]);

    assert!(s.mailbox.answer(&request.id, true, None).unwrap());
    assert_eq!(decision(&s.reply(call).await), json!({"behavior": "allow"}));
}

#[tokio::test]
async fn a_deny_from_the_core_carries_its_message() {
    let mut s = Shim::start().await;
    let call = s.approve("Edit", json!({"file_path": "a.rs"})).await;
    let (request, _) = s.shown().await;
    s.mailbox
        .answer(&request.id, false, Some("Not now".into()))
        .unwrap();
    assert_eq!(
        decision(&s.reply(call).await),
        json!({"behavior": "deny", "message": "Not now"})
    );
}

/// Writes an answer into `ans/` directly, as something other than the core's watcher would.
fn plant(s: &Shim, id: &str, body: &str) {
    let ans = s.mailbox.dir().join("ans");
    fs::write(ans.join(format!("{id}.json.tmp")), body).unwrap();
    fs::rename(
        ans.join(format!("{id}.json.tmp")),
        ans.join(format!("{id}.json")),
    )
    .unwrap();
}

fn denied(d: &Value) -> bool {
    d["behavior"] == "deny" && d["message"].as_str().is_some_and(|m| !m.is_empty())
}

#[tokio::test]
async fn an_allow_for_a_different_request_is_denied() {
    let mut s = Shim::start().await;
    let call = s.approve("Bash", json!({"command": "ls"})).await;
    let (request, bytes) = s.shown().await;
    // The user was shown another command than the one the shim asked about.
    let swapped = bytes.replace("\"ls\"", "\"rm -rf x\"");
    assert_ne!(swapped, bytes);
    let answer = MailAnswer {
        id: request.id.clone(),
        request_bytes: swapped,
        allow: true,
        message: None,
    };
    plant(&s, &request.id, &serde_json::to_string(&answer).unwrap());
    assert!(denied(&decision(&s.reply(call).await)));
}

#[tokio::test]
async fn an_answer_naming_another_id_or_unreadable_is_denied() {
    let bodies: [fn(&str, &str) -> String; 3] = [
        |id, bytes| {
            serde_json::to_string(&MailAnswer {
                id: format!("{id}0"),
                request_bytes: bytes.into(),
                allow: true,
                message: None,
            })
            .unwrap()
        },
        |_, _| "{\"allow\": true".to_string(),
        |_, bytes| format!(r#"{{"request_bytes": {bytes:?}, "allow": "yes"}}"#),
    ];
    for body in bodies {
        let mut s = Shim::start().await;
        let call = s.approve("Bash", json!({"command": "ls"})).await;
        let (request, bytes) = s.shown().await;
        plant(&s, &request.id, &body(&request.id, &bytes));
        assert!(denied(&decision(&s.reply(call).await)));
    }
}

#[tokio::test]
async fn with_no_answer_the_tool_keeps_waiting() {
    let mut s = Shim::start().await;
    let call = s.approve("Bash", json!({"command": "ls"})).await;
    let (request, _) = s.shown().await;
    // Nothing comes back while nobody answers: no timeout turns into a yes or a no.
    assert!(
        timeout(Duration::from_secs(3), s.out.next_line())
            .await
            .is_err(),
        "the shim replied without an answer"
    );
    assert!(s.child.try_wait().unwrap().is_none(), "the shim exited");
    s.mailbox.answer(&request.id, true, None).unwrap();
    assert_eq!(decision(&s.reply(call).await), json!({"behavior": "allow"}));
}

#[tokio::test]
async fn two_calls_get_two_requests_and_each_its_own_answer() {
    let mut s = Shim::start().await;
    let a = s.approve("Bash", json!({"command": "a"})).await;
    let (ra, _) = s.shown().await;
    let b = s.approve("Bash", json!({"command": "b"})).await;
    let (rb, _) = s.shown().await;
    assert_ne!(ra.id, rb.id);
    s.mailbox
        .answer(&rb.id, false, Some("no b".into()))
        .unwrap();
    s.mailbox.answer(&ra.id, true, None).unwrap();
    assert_eq!(decision(&s.reply(a).await), json!({"behavior": "allow"}));
    assert_eq!(
        decision(&s.reply(b).await),
        json!({"behavior": "deny", "message": "no b"})
    );
}

#[tokio::test]
async fn a_mailbox_that_is_not_a_task_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_igris"))
        .args(["mcp-approve", "--mailbox"])
        .arg(dir.path())
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("req"));
}

#[tokio::test]
async fn a_task_that_may_delegate_starts_a_child_and_gets_its_result() {
    let mut s = Shim::start_with(&["--delegate"]).await;
    let list = s.call("tools/list", json!({})).await;
    let mut names: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["approve", "child_result", "delegate"]);
    let text = |r: &Value| {
        r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    let args = json!({"name": "delegate", "arguments": {"title": "Write the parser", "task": "In src/, …"}});
    let call = s.request("tools/call", args).await;
    let (request, _) = s.shown().await;
    assert_eq!(request.ask, MailAsk::Delegate);
    // The title leads: the child's id, its commit and the logs are named after the first line.
    assert_eq!(
        request.input,
        json!({"task": "Write the parser\n\nIn src/, …"})
    );
    let id = Some("write-the-parser-0a1b".to_owned());
    assert!(s.mailbox.answer(&request.id, true, id).unwrap());
    let said = text(&s.reply(call).await);
    assert!(said.contains("write-the-parser-0a1b"), "{said}");

    let args = json!({"name": "child_result", "arguments": {"child": "write-the-parser-0a1b"}});
    let call = s.request("tools/call", args.clone()).await;
    let (request, _) = s.shown().await;
    assert_eq!(request.ask, MailAsk::ChildResult);
    assert_eq!(request.input, json!({"child": "write-the-parser-0a1b"}));
    let report = Some("It works.".to_owned());
    assert!(s.mailbox.answer(&request.id, true, report).unwrap());
    let reply = s.reply(call).await;
    assert_eq!(text(&reply), "It works.");
    assert_ne!(reply["result"]["isError"], true);

    let call = s.request("tools/call", args).await;
    let (request, _) = s.shown().await;
    let why = Some("No such child.".to_owned());
    assert!(s.mailbox.answer(&request.id, false, why).unwrap());
    let reply = s.reply(call).await;
    assert_eq!(text(&reply), "No such child.");
    assert_eq!(reply["result"]["isError"], true);
}
