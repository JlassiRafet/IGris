//! `codex exec --json` → `AgentEvent`, from runs recorded with the real Codex (0.175.0) under
//! IGris's own arguments inside srt; paths scrubbed (`tests/fixtures/codex/`). `sub-agent.jsonl`
//! was recorded outside srt.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use igris_agents::codex::{self, parse_line};
use igris_contracts::{AgentError, AgentEvent, ToolKind, TurnOutcome};

fn events(recording: &str) -> Vec<AgentEvent> {
    recording
        .lines()
        .flat_map(|l| parse_line(l).unwrap())
        .collect()
}

/// Codex reports its own sub-agents' work only as waiting for it; that is shown once.
#[test]
fn waiting_for_a_sub_agent_is_shown() {
    let shown: Vec<_> = events(include_str!("fixtures/codex/sub-agent.jsonl"))
        .into_iter()
        .filter(|e| matches!(e, AgentEvent::ToolUse { .. }))
        .collect();
    assert_eq!(
        shown,
        [AgentEvent::ToolUse {
            kind: ToolKind::Other,
            title: "sub-agent".into(),
            detail: "wait".into(),
        }]
    );
}

#[test]
fn a_run_starts_says_what_it_does_once_and_ends_with_its_usage() {
    let ev = events(include_str!("fixtures/codex/add-a-file.jsonl"));
    // Each of Codex's messages is a whole one: it ends its line.
    let text = |t: &str| AgentEvent::Text {
        delta: format!("{t}\n"),
    };
    let tool = |kind, title: &str, detail: &str| AgentEvent::ToolUse {
        kind,
        title: title.into(),
        detail: detail.into(),
    };
    assert_eq!(
        ev,
        [
            AgentEvent::Started {
                session_id: Some("01a2cd7b-b342-76e3-857b-cedcde7813e5".into()),
                version: None,
                capabilities: serde_json::Value::Null,
            },
            text("I’ll add `calc.py` and check it with one Python command."),
            tool(ToolKind::Edit, "add", "/work/calc.py"),
            tool(
                ToolKind::Execute,
                "command",
                "/usr/bin/bash -lc \"python3 -B -c 'from calc import add; assert add(2, 3) == 5'\"",
            ),
            text(
                "I added `add(a, b)` to [calc.py](/work/calc.py) and verified with `python3 -c` \
                 that `add(2, 3)` returns `5`."
            ),
            AgentEvent::Usage {
                cost_usd: None,
                estimate: false,
                input_tokens: Some(37069),
                output_tokens: Some(173),
            },
            AgentEvent::TurnEnded {
                outcome: TurnOutcome::Completed
            },
        ]
    );
}

#[test]
fn a_failed_turn_says_why_and_a_warning_isnt_a_failure() {
    let ev = events(include_str!("fixtures/codex/refused-model.jsonl"));
    assert_eq!(ev.len(), 2, "{ev:?}");
    let AgentEvent::TurnEnded {
        outcome: TurnOutcome::Failed { message },
    } = &ev[1]
    else {
        panic!("{ev:?}")
    };
    assert!(message.contains("'no-such-model' model is not supported"));
}

#[test]
fn other_items_become_what_they_are_and_unknown_ones_say_nothing() {
    let one = |l: &str| parse_line(l).unwrap();
    assert_eq!(
        one(r#"{"type":"item.completed","item":{"id":"1","type":"reasoning","text":"Hm."}}"#),
        [AgentEvent::Thought { text: "Hm.".into() }]
    );
    assert_eq!(
        one(
            r#"{"type":"item.started","item":{"id":"1","type":"mcp_tool_call","server":"igris","tool":"delegate","arguments":{},"status":"in_progress"}}"#
        ),
        [AgentEvent::ToolUse {
            kind: ToolKind::Other,
            title: "igris".into(),
            detail: "delegate".into()
        }]
    );
    for silent in [
        "",
        r#"{"type":"turn.started"}"#,
        r#"{"type":"item.updated","item":{"id":"1","type":"todo_list","items":[]}}"#,
        r#"{"type":"item.completed","item":{"id":"1","type":"something_new"}}"#,
        r#"{"type":"error","message":"Reconnecting... 2/5"}"#,
        r#"{"type":"something.new"}"#,
    ] {
        assert_eq!(one(silent), [], "{silent}");
    }
    for bad in ["not json", "[]", r#"{"no":"type"}"#] {
        assert!(
            matches!(parse_line(bad), Err(AgentError::Protocol(_))),
            "{bad}"
        );
    }
}

#[test]
fn the_arguments_leave_the_limits_to_the_sandbox_and_the_prompt_to_stdin() {
    let a = codex::args(None, None).unwrap();
    assert_eq!(a[0], "exec");
    assert_eq!(a.last().unwrap(), "-");
    for flag in [
        "--json",
        "--ignore-user-config",
        "--ignore-rules",
        // Codex's own sandbox can't nest in the task's.
        "--dangerously-bypass-approvals-and-sandbox",
        // A search runs at the provider, past the sandbox's network rules.
        "web_search=\"disabled\"",
        "analytics.enabled=false",
    ] {
        assert!(a.iter().any(|x| x == flag), "{flag} is missing: {a:?}");
    }
    let id = "01a2cd7b-b342-76e3-857b-cedcde7813e5";
    let a = codex::args(Some("gpt-x"), Some(id)).unwrap();
    assert_eq!(a[..2], ["exec", "resume"]);
    assert_eq!(a[a.len() - 2..], [id, "-"]);
    assert!(a.windows(2).any(|w| w == ["--model", "gpt-x"]), "{a:?}");
    for bad in ["--last", "", "../../etc", "01a2cd7b b342"] {
        assert!(codex::args(None, Some(bad)).is_err(), "{bad:?}");
    }
}

/// A login with a token that expires at `exp`, unsigned.
fn login(exp: i64) -> String {
    let b64 = |s: &str| {
        const SET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        s.as_bytes()
            .chunks(3)
            .flat_map(|c| {
                let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
                (0..=c.len()).map(move |i| SET[(n >> (18 - 6 * i) & 63) as usize] as char)
            })
            .collect::<String>()
    };
    let access = format!("{}.{}.sig", b64("{}"), b64(&format!(r#"{{"exp":{exp}}}"#)));
    serde_json::json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": "id", "access_token": access, "refresh_token": "secret-refresh",
            "account_id": "acc"
        },
        "last_refresh": "2026-12-31T00:00:00Z"
    })
    .to_string()
}

#[test]
fn a_task_gets_the_sign_in_without_what_renews_it() {
    let l = codex::sign_in(&login(1_800_000_000)).unwrap();
    assert_eq!(l.expires, Some(1_800_000_000));
    assert!(!l.copy.contains("secret-refresh"));
    let mut want: serde_json::Value = serde_json::from_str(&login(1_800_000_000)).unwrap();
    want["tokens"]["refresh_token"] = "".into();
    let got: serde_json::Value = serde_json::from_str(&l.copy).unwrap();
    assert_eq!(got, want);
    assert!(!format!("{l:?}").contains("id_token"), "printed a sign-in");
}

#[test]
fn a_sign_in_igris_never_tested_is_refused_without_quoting_it() {
    let key = r#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-very-secret","tokens":null}"#;
    for (text, why) in [
        (key, "ChatGPT"),
        ("{\"tokens\": sk-very-secret", "read"),
        (r#"{"auth_mode":"chatgpt","tokens":{}}"#, "codex login"),
    ] {
        let e = codex::sign_in(text).unwrap_err();
        assert!(e.contains(why), "{e}");
        assert!(!e.contains("very-secret"), "{e}");
    }
}

fn program(at: &Path, text: &[u8]) {
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    fs::write(at, text).unwrap();
    fs::set_permissions(at, fs::Permissions::from_mode(0o755)).unwrap();
}

/// npm and Linux packages put a script named `codex` on `PATH`; what runs in the sandbox is the
/// program it starts, with the files beside it.
#[test]
fn codexs_own_program_is_found_behind_the_script_on_path() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let pkg = root.join("lib/node_modules/@openai/codex");
    program(&pkg.join("bin/codex.js"), b"#!/usr/bin/env node\n");
    let vendor = pkg.join("node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl");
    program(&vendor.join("bin/codex"), b"\x7fELF");
    fs::write(vendor.join("codex-package.json"), "{}").unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    symlink(pkg.join("bin/codex.js"), root.join("bin/codex")).unwrap();
    // An unknown wrapper earlier on PATH is passed over.
    program(&root.join("wrap/codex"), b"#!/bin/sh\nexec something\n");
    let path = std::env::join_paths([root.join("wrap"), root.join("bin")]).unwrap();
    let found = codex::locate(None, Some(&path)).unwrap();
    assert_eq!(found, vendor.join("bin/codex"));
    assert_eq!(codex::install(&found), vendor);

    // Alone, a program is all there is to show.
    program(&root.join("alone/codex"), b"\x7fELF");
    let found = codex::locate(Some(&root.join("alone/codex")), None).unwrap();
    assert_eq!(codex::install(&found), root.join("alone/codex"));

    let only = std::env::join_paths([root.join("wrap")]).unwrap();
    let e = codex::locate(None, Some(&only)).unwrap_err().to_string();
    assert!(
        e.contains("is a script") && e.contains("IGRIS_CODEX"),
        "{e}"
    );
    assert!(matches!(
        codex::locate(None, None),
        Err(AgentError::NotFound(_))
    ));
}

/// Older Codex versions wrote no `auth_mode`; Codex reads such a file as ChatGPT, unless it
/// holds an API key.
#[test]
fn a_sign_in_that_names_no_mode_is_chatgpt_unless_it_holds_an_api_key() {
    let legacy =
        r#"{"OPENAI_API_KEY":null,"tokens":{"access_token":"a","refresh_token":"very-secret"}}"#;
    let copy = codex::sign_in(legacy).unwrap().copy;
    assert!(!copy.contains("very-secret"), "{copy}");
    let key = r#"{"OPENAI_API_KEY":"sk-very-secret","tokens":{"access_token":"a"}}"#;
    let e = codex::sign_in(key).unwrap_err();
    assert!(e.contains("ChatGPT") && !e.contains("very-secret"), "{e}");
}

/// A ChatGPT login also stores a billable API key, and Codex's file has room for more
/// credentials. The task's copy is built from what Codex needs, and nothing else.
#[test]
fn the_copy_of_the_sign_in_holds_no_other_credential() {
    let auth = r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"sk-very-secret",
        "personal_access_token":"very-secret","bedrock_api_key":{"api_key":"very-secret"},
        "agent_identity":"very-secret","a_later_credential":"very-secret",
        "tokens":{"id_token":"i","access_token":"a","refresh_token":"very-secret",
            "account_id":"c","a_later_token":"very-secret"},
        "last_refresh":"2026-01-01T00:00:00Z"}"#;
    let copy = codex::sign_in(auth).unwrap().copy;
    assert!(!copy.contains("very-secret"), "{copy}");
    let got: serde_json::Value = serde_json::from_str(&copy).unwrap();
    assert_eq!(
        got,
        serde_json::json!({
            "auth_mode": "chatgpt", "OPENAI_API_KEY": null,
            "tokens": {"id_token": "i", "access_token": "a", "refresh_token": "", "account_id": "c"},
            "last_refresh": "2026-01-01T00:00:00Z"
        })
    );
}

/// A relative or empty `PATH` entry would take a program out of whatever repo IGris is in.
#[test]
fn a_codex_named_by_a_relative_path_entry_is_not_run() {
    let d = tempfile::tempdir_in(".").unwrap();
    let name = Path::new(d.path().file_name().unwrap());
    program(&name.join("codex"), b"\x7fELF");
    let path = std::env::join_paths([name, Path::new("")]).unwrap();
    let found = codex::locate(None, Some(&path));
    assert!(matches!(found, Err(AgentError::NotFound(_))), "{found:?}");
    let absolute = std::env::current_dir().unwrap().join(name);
    assert_eq!(
        codex::locate(None, Some(absolute.as_os_str())).unwrap(),
        absolute.join("codex").canonicalize().unwrap()
    );
}

/// What Codex 0.175.0 says when the server refuses its sign-in, or when it then tries to renew
/// the task's copy.
#[test]
fn a_refused_sign_in_says_how_to_sign_in_again() {
    let failed = |message: &str| {
        let line = serde_json::json!({"type": "turn.failed", "error": {"message": message}});
        match &parse_line(&line.to_string()).unwrap()[..] {
            [
                AgentEvent::TurnEnded {
                    outcome: TurnOutcome::Failed { message },
                },
            ] => message.clone(),
            other => panic!("{other:?}"),
        }
    };
    for refused in [
        "workspace routing discovery unauthorized (401)",
        "error sending request for url (https://auth.openai.com/oauth/token)",
        "unexpected status 401 Unauthorized: {}, url: https://chatgpt.com/backend-api/codex/responses",
        "Your access token could not be refreshed. Please log out and sign in again.",
    ] {
        let said = failed(refused);
        assert!(
            said.starts_with(refused) && said.contains("`codex login`"),
            "{said}"
        );
    }
    assert_eq!(failed("out of credits"), "out of credits");
}

/// What Codex prints can end up in a task's log, the task's own copy of the sign-in in it too.
#[test]
fn the_sign_ins_values_are_hidden_also_when_cut_off() {
    let auth = serde_json::json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "id_token": "idhead.idbody-aaaaaaaaaa.idsign",
            "access_token": "achead.acbody_aaaaaaaaaa.acsign",
            "refresh_token": "never-copied",
            "account_id": "0b0e9a34-1111-2222-3333-444455556666",
        },
    });
    let sign_in = codex::sign_in(&auth.to_string()).unwrap();
    let said = sign_in.hide(
        "body_aaaaaaaaaa.acsign\",\"id_token\":\"idhead.idbody-aaaaaaaaaa.idsign\", \
         0b0e9a34-1111-2222-3333-444455556666 (os error 2) at /usr/lib/codex-0.175.0",
    );
    assert_eq!(
        said,
        "[hidden]\",\"id_token\":\"[hidden]\", [hidden] (os error 2) at /usr/lib/codex-0.175.0"
    );
}

/// A real token is longer than a message may be, so the cut falls inside it and the advice follows.
#[test]
fn a_long_token_in_a_refusal_is_hidden() {
    let digits = |from: u32| {
        (from..from + 200)
            .map(|i| i.to_string())
            .collect::<String>()
    };
    let token = [digits(1000), digits(2000), digits(3000)].join(".");
    let auth = serde_json::json!({
        "auth_mode": "chatgpt",
        "tokens": {"id_token": "a.b.c", "access_token": token, "refresh_token": "r"},
    });
    let sign_in = codex::sign_in(&auth.to_string()).unwrap();
    for message in [
        format!("401 Unauthorized for token {token}"),
        format!("401 Unauthorized for token {}...", &token[..300]),
        format!("401 Unauthorized for token_{token}_x"),
    ] {
        let said = sign_in.hide(&codex::why_failed(&message));
        assert!(!said.contains("1001100210031004"), "{said}");
        assert!(!said.contains("2001200220032004"), "{said}");
        assert!(said.contains("`codex login`"), "{said}");
    }
}

/// The reason goes through `why_failed` twice: as Codex gives it, and when the run is over.
#[test]
fn the_advice_to_sign_in_again_is_kept_and_reads_well() {
    let twice = |m: &str| codex::why_failed(&codex::why_failed(m));
    let late = twice(&format!("{} unauthorized", "x ".repeat(600)));
    assert!(late.ends_with("run `codex login`"), "{late}");
    assert_eq!(
        twice("Please sign in again."),
        "Please sign in again. Your Codex sign-in was refused; run `codex login`"
    );
}

/// A mise or asdf shim is one program for every tool: run by its own path, it isn't Codex.
#[test]
fn a_shim_on_path_gives_way_to_codex_itself() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    program(&root.join("usr/mise"), b"\x7fELF");
    fs::create_dir(root.join("shims")).unwrap();
    symlink(root.join("usr/mise"), root.join("shims/codex")).unwrap();
    program(&root.join("real/codex"), b"\x7fELF");
    let find = |dirs: &[&str]| {
        let path = std::env::join_paths(dirs.iter().map(|d| root.join(d))).unwrap();
        codex::locate(None, Some(&path))
    };
    assert_eq!(find(&["shims", "real"]).unwrap(), root.join("real/codex"));
    let only = find(&["shims"]).unwrap_err().to_string();
    assert!(only.contains("IGRIS_CODEX"), "{only}");
}
