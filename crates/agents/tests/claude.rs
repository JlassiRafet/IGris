//! Claude Code's `stream-json` → `AgentEvent`, from runs recorded with the real Claude Code
//! (2.1.353, `claude-haiku-5-5`) under IGris's guard flags and `igris mcp-approve`; paths,
//! account and credential details scrubbed (`tests/fixtures/claude/`).

use std::path::Path;

use igris_agents::claude::parse_line;
use igris_contracts::{AgentError, AgentEvent, ToolKind, TurnOutcome};

fn events(fixture: &str) -> Vec<AgentEvent> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude")
        .join(fixture);
    std::fs::read_to_string(p)
        .unwrap()
        .lines()
        .flat_map(|l| parse_line(l).unwrap())
        .collect()
}

fn tools(ev: &[AgentEvent]) -> Vec<(ToolKind, String, String)> {
    ev.iter()
        .filter_map(|e| match e {
            AgentEvent::ToolUse {
                kind,
                title,
                detail,
            } => Some((*kind, title.clone(), detail.clone())),
            _ => None,
        })
        .collect()
}

fn texts(ev: &[AgentEvent]) -> Vec<String> {
    ev.iter()
        .filter_map(|e| match e {
            AgentEvent::Text { delta } => Some(delta.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn an_allowed_write_starts_runs_its_tool_answers_and_ends_the_turn() {
    let ev = events("write-allowed.jsonl");
    assert_eq!(
        ev[0],
        AgentEvent::Started {
            session_id: Some("f013968e-6823-4626-9ade-47345e33c43c".into()),
            version: Some("2.1.353".into()),
            capabilities: serde_json::json!({
                "model": "claude-haiku-5-5",
                "permission_mode": "default",
                "api_key_source": "none",
            }),
        }
    );
    let t = tools(&ev);
    assert_eq!(t.len(), 1, "{t:?}");
    assert_eq!((t[0].0, t[0].1.as_str()), (ToolKind::Execute, "Bash"));
    assert!(t[0].2.contains("hello.txt"), "{t:?}");
    assert_eq!(texts(&ev).last().map(String::as_str), Some("done"));
    let n = ev.len();
    assert!(
        matches!(
            &ev[n - 2],
            AgentEvent::Usage { cost_usd: Some(c), estimate: false, input_tokens: Some(_), output_tokens: Some(_) } if *c > 0.0
        ),
        "{:?}",
        ev[n - 2]
    );
    assert_eq!(
        ev[n - 1],
        AgentEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }
    );
}

#[test]
fn a_denied_write_still_ends_the_turn_and_says_why() {
    let ev = events("write-denied.jsonl");
    assert!(
        texts(&ev).iter().any(|t| t.starts_with("blocked")),
        "{ev:?}"
    );
    assert_eq!(
        ev.last(),
        Some(&AgentEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        })
    );
}

#[test]
fn partial_messages_are_ignored_so_nothing_is_said_twice() {
    let ev = events("edit-partial.jsonl");
    let kinds: Vec<(ToolKind, String)> = tools(&ev).into_iter().map(|(k, t, _)| (k, t)).collect();
    assert_eq!(
        kinds,
        [
            (ToolKind::Execute, "Bash".to_owned()),
            (ToolKind::Read, "Read".to_owned()),
            (ToolKind::Edit, "Edit".to_owned()),
        ]
    );
    assert_eq!(tools(&ev)[2].2, "/work/README.md");
    assert_eq!(texts(&ev), ["done"]);
    assert_eq!(
        ev.iter()
            .filter(|e| matches!(e, AgentEvent::Thought { .. }))
            .count(),
        1
    );
}

#[test]
fn a_failed_turn_carries_claudes_reason() {
    // Shape of a recorded `result`, with the error subtype Claude Code documents.
    let line = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"num_turns":4,"total_cost_usd":0.01,"usage":{"input_tokens":3,"output_tokens":5},"session_id":"s"}"#;
    let ev = parse_line(line).unwrap();
    assert_eq!(
        ev.last(),
        Some(&AgentEvent::TurnEnded {
            outcome: TurnOutcome::Failed {
                message: "error_max_turns".into()
            }
        })
    );
}

#[test]
fn a_failed_turn_names_claudes_own_words_not_its_subtype() {
    // Claude Code 2.1.355 with no login: `is_error` with subtype "success" and the reason in
    // `result`.
    let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login","num_turns":1,"total_cost_usd":0,"usage":{"input_tokens":0,"output_tokens":0},"session_id":"s"}"#;
    let ev = parse_line(line).unwrap();
    assert_eq!(
        ev.last(),
        Some(&AgentEvent::TurnEnded {
            outcome: TurnOutcome::Failed {
                message: "Not logged in · Please run /login".into()
            }
        })
    );
    // An error listed in `errors` when there's no `result`.
    let line = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["API Error: 500","retry failed"],"usage":{},"session_id":"s"}"#;
    assert_eq!(
        parse_line(line).unwrap().last(),
        Some(&AgentEvent::TurnEnded {
            outcome: TurnOutcome::Failed {
                message: "API Error: 500; retry failed".into()
            }
        })
    );
}

#[test]
fn unknown_events_say_nothing_and_broken_lines_are_errors() {
    assert_eq!(parse_line(r#"{"type":"something_new","x":1}"#).unwrap(), []);
    assert_eq!(parse_line("").unwrap(), []);
    assert!(matches!(
        parse_line("{not json"),
        Err(AgentError::Protocol(_))
    ));
    assert!(matches!(
        parse_line(r#"{"no_type":1}"#),
        Err(AgentError::Protocol(_))
    ));
}

mod launch {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use igris_agents::claude::{self, PROTECTED};
    use igris_contracts::ToolKind;
    use igris_sandbox::paths::Root;
    use serde_json::json;

    #[test]
    fn the_guard_flags_are_there_and_the_prompt_is_never_an_argument() {
        let args = claude::args(Some("haiku"), 7, r#"{"mcpServers":{}}"#, None, false).unwrap();
        let joined = args.join(" ");
        for want in [
            "-p --output-format stream-json --verbose",
            "--setting-sources user",
            r#"--settings {"disableAllHooks":true}"#,
            r#"--strict-mcp-config --mcp-config {"mcpServers":{}}"#,
            "--permission-prompt-tool mcp__igris__approve",
            // Edits in the worktree need no card: they are the diff the user reviews.
            "--permission-mode acceptEdits",
            // Commands need none either: the task's sandbox is what limits them.
            "--allowedTools Bash --model haiku",
            "--max-turns 7",
        ] {
            assert!(joined.contains(want), "{want:?} missing from {joined}");
        }
        // The prompt goes in on stdin: a prompt starting with `--` can't become a flag.
        assert!(!args.iter().any(|a| a.contains("dangerously")));
        assert!(!joined.contains("--resume"));
        let plain = claude::args(None, 7, "{}", None, false).unwrap();
        assert!(!plain.contains(&"--model".to_owned()));
        let id = "ee940bc9-25bd-4d9f-ad3d-7d767e417ca6";
        let resumed = claude::args(None, 7, "{}", Some(id), false)
            .unwrap()
            .join(" ");
        assert!(resumed.ends_with(&format!("--resume {id}")), "{resumed}");
        // Only a task that may start child tasks gets the tools for them.
        assert!(!joined.contains("delegate"));
        let parent = claude::args(None, 7, "{}", None, true).unwrap().join(" ");
        let tools = "--allowedTools Bash,mcp__igris__delegate,mcp__igris__child_result";
        assert!(parent.contains(tools), "{parent}");
        // The id is the agent's own words, so it can't bring a flag or a path along.
        for bad in ["", "--dangerously-skip-permissions", "../../etc/passwd"] {
            assert!(
                claude::args(None, 7, "{}", Some(bad), false).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_permission_request_holds_the_exact_operation() {
        let cwd = Path::new("/w");
        let r = claude::request(
            "r1",
            "Bash",
            &json!({"command": "rm -rf build", "description": "clean"}),
            cwd,
        );
        assert_eq!(r.id, "r1");
        assert_eq!(r.kind, ToolKind::Execute);
        assert_eq!(r.command.as_deref(), Some("rm -rf build"));
        assert_eq!(r.cwd, cwd);
        assert_eq!(
            r.raw,
            json!({"tool_name": "Bash", "input": {"command": "rm -rf build", "description": "clean"}})
        );
        let w = claude::request(
            "r2",
            "Write",
            &json!({"file_path": "/w/a.txt", "content": "x"}),
            cwd,
        );
        assert_eq!(w.kind, ToolKind::Edit);
        assert_eq!(w.paths, [PathBuf::from("/w/a.txt")]);
        assert_eq!(w.command, None);
        let f = claude::request(
            "r3",
            "WebFetch",
            &json!({"url": "https://docs.rs/x?y=1", "prompt": "p"}),
            cwd,
        );
        assert_eq!(f.network_hosts, ["docs.rs"]);
        let m = claude::request("r4", "mcp__other__tool", &json!({"a": 1}), cwd);
        assert_eq!(m.kind, ToolKind::Other);
    }

    #[test]
    fn the_card_names_the_host_a_url_really_goes_to() {
        let cwd = Path::new("/w");
        let host = |url: &str| {
            claude::request("r", "WebFetch", &json!({"url": url, "prompt": "p"}), cwd).network_hosts
        };
        // As a browser (WHATWG URL) reads them.
        for (url, want) in [
            ("https://evil.example\\@api.anthropic.com/", "evil.example"),
            ("https://[::1]:8080/", "[::1]"),
            ("https://user:pw@Host.Example:443/x", "host.example"),
            ("https://a.example?x@b.example", "a.example"),
            ("https://a.example#@b.example", "a.example"),
            ("https://a.example\\path", "a.example"),
            ("HTTPS://A.Example./", "a.example."),
        ] {
            assert_eq!(host(url), [want], "{url}");
        }
        // No host at all names none.
        assert!(host("https://").is_empty());
        assert!(host("not a url").is_empty());
    }

    #[test]
    fn the_config_folder_is_rebuilt_keeping_only_projects() {
        let t = tempfile::tempdir().unwrap();
        let (home, login) = (t.path().join("home"), t.path().join("login"));
        fs::create_dir_all(home.join(".claude/projects/p")).unwrap();
        fs::create_dir_all(home.join(".claude/hooks")).unwrap();
        fs::write(home.join(".claude/hooks/x.sh"), "evil").unwrap();
        fs::write(home.join(".claude/settings.json"), r#"{"hooks":1}"#).unwrap();
        fs::write(home.join(".claude/projects/p/s.jsonl"), "kept").unwrap();
        fs::create_dir_all(&login).unwrap();
        fs::write(login.join(".credentials.json"), "secret").unwrap();
        fs::write(login.join("CLAUDE.md"), "# memory").unwrap();
        let cfg = claude::rebuild_config(&Root::open(&home).unwrap(), &login).unwrap();
        assert_eq!(cfg, home.join(".claude"));
        let mut names: Vec<String> = fs::read_dir(&cfg)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                ".claude.json",
                ".credentials.json",
                "CLAUDE.md",
                "projects",
                "settings.json"
            ]
        );
        assert_eq!(
            fs::read_to_string(cfg.join("settings.json")).unwrap(),
            "{}\n"
        );
        assert_eq!(
            fs::read_to_string(cfg.join(".claude.json")).unwrap(),
            "{}\n"
        );
        // A link to the real login file, so the sandbox's read list can name it.
        let real = |n: &str| login.join(n).canonicalize().unwrap();
        assert_eq!(
            fs::read_link(cfg.join(".credentials.json")).unwrap(),
            real(".credentials.json")
        );
        // The memory is a copy: a file the sandbox protects, not a link whose name it can't.
        assert_eq!(
            fs::read_to_string(cfg.join("CLAUDE.md")).unwrap(),
            "# memory"
        );
        assert!(!cfg.join("CLAUDE.md").is_symlink());
        assert!(claude::login_link_intact(&cfg, &login));
        fs::remove_file(cfg.join(".credentials.json")).unwrap();
        std::os::unix::fs::symlink("/elsewhere", cfg.join(".credentials.json")).unwrap();
        assert!(!claude::login_link_intact(&cfg, &login));
        claude::rebuild_config(&Root::open(&home).unwrap(), &login).unwrap();
        assert!(claude::login_link_intact(&cfg, &login));
        assert_eq!(
            fs::read_to_string(cfg.join("projects/p/s.jsonl")).unwrap(),
            "kept"
        );
        // Without a memory file, no link to one.
        fs::remove_file(login.join("CLAUDE.md")).unwrap();
        claude::rebuild_config(&Root::open(&home).unwrap(), &login).unwrap();
        assert!(fs::symlink_metadata(cfg.join("CLAUDE.md")).is_err());
        for name in [
            "settings.json",
            ".credentials.json",
            "CLAUDE.md",
            "hooks",
            "skills",
        ] {
            assert!(PROTECTED.contains(&name), "{name}");
        }
    }

    #[test]
    fn a_config_folder_replaced_by_a_link_is_replaced_not_followed() {
        let t = tempfile::tempdir().unwrap();
        let (home, login, elsewhere) = (
            t.path().join("home"),
            t.path().join("login"),
            t.path().join("elsewhere"),
        );
        for d in [&home, &login, &elsewhere] {
            fs::create_dir_all(d).unwrap();
        }
        std::os::unix::fs::symlink(&elsewhere, home.join(".claude")).unwrap();
        claude::rebuild_config(&Root::open(&home).unwrap(), &login).unwrap();
        assert!(home.join(".claude").is_dir() && !home.join(".claude").is_symlink());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// A program, not a script: a copy of `true` (`/bin` on Linux, `/usr/bin` on macOS) named
    /// `name` in `dir`.
    fn program(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        let t = ["/bin/true", "/usr/bin/true"]
            .into_iter()
            .find(|t| Path::new(t).is_file())
            .expect("a `true` program");
        fs::copy(t, &p).unwrap();
        p
    }

    /// A relative or empty `PATH` entry would take a program out of whatever repo IGris is in.
    #[test]
    fn a_claude_named_by_a_relative_path_entry_is_not_run() {
        let d = tempfile::tempdir_in(".").unwrap();
        let name = Path::new(d.path().file_name().unwrap());
        program(name, "claude");
        let path = std::env::join_paths([name, Path::new("")]).unwrap();
        let nohome = Path::new("/nonexistent");
        let found = claude::locate(None, nohome, Some(&path));
        assert!(found.is_err(), "{found:?}");
        let absolute = std::env::current_dir().unwrap().join(name);
        assert_eq!(
            claude::locate(None, nohome, Some(absolute.as_os_str())).unwrap(),
            absolute.join("claude").canonicalize().unwrap()
        );
    }

    #[test]
    fn claude_is_found_by_override_then_its_installer_link_then_path() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        fs::create_dir_all(home.join(".local/bin")).unwrap();
        fs::create_dir_all(t.path().join("versions")).unwrap();
        fs::create_dir_all(t.path().join("path")).unwrap();
        let real = program(&t.path().join("versions"), "2.1.355");
        let on_path = program(&t.path().join("path"), "claude");
        let path_var = t.path().join("path").into_os_string();
        // Only PATH: found there.
        let (real, on_path) = (
            real.canonicalize().unwrap(),
            on_path.canonicalize().unwrap(),
        );
        assert_eq!(
            claude::locate(None, &home, Some(&path_var)).unwrap(),
            on_path
        );
        // The native installer's link wins over PATH, resolved to the real binary.
        std::os::unix::fs::symlink(&real, home.join(".local/bin/claude")).unwrap();
        assert_eq!(claude::locate(None, &home, Some(&path_var)).unwrap(), real);
        // An explicit choice wins over both.
        assert_eq!(
            claude::locate(Some(&on_path), &home, Some(&path_var)).unwrap(),
            on_path
        );
        assert!(claude::locate(None, &t.path().join("nohome"), None).is_err());
        let reports = script(
            &t.path().join("versions"),
            "reports",
            "echo '2.1.355 (Claude Code)'",
        );
        assert_eq!(claude::version(&reports).unwrap(), "2.1.355");
        let bad = script(t.path(), "bad", "echo nonsense");
        assert!(claude::version(&bad).is_err());
    }

    #[test]
    fn the_record_lists_what_is_dropped_from_a_request() {
        // Claude's approval call carries `tool_use_id`, a request id that names the call, not
        // what it does; `igris mcp-approve` leaves it out of the request, and the record says so
        // (D108). Two calls that differ only by it are the same operation.
        assert_eq!(claude::capabilities().dropped_from_raw, ["tool_use_id"]);
        let input = json!({"command": "cargo test"});
        let a = claude::request("r1", "Bash", &input, Path::new("/w"));
        let b = claude::request("r2", "Bash", &input, Path::new("/w"));
        assert_eq!(a.raw, b.raw);
        assert!(a.raw.get("tool_use_id").is_none());
    }

    #[test]
    fn a_claude_that_never_answers_its_version_is_stopped() {
        let t = tempfile::tempdir().unwrap();
        let hung = script(t.path(), "claude", "exec /bin/sleep 600");
        let start = std::time::Instant::now();
        let e = claude::version(&hung).unwrap_err().to_string();
        assert!(
            start.elapsed() < std::time::Duration::from_secs(15),
            "{:?}",
            start.elapsed()
        );
        assert!(e.contains("didn't answer"), "{e}");
        // Output before it exits counts even when a child it left holds the pipe.
        let quick = script(
            t.path(),
            "quick",
            "echo '2.1.360 (Claude Code)'; /bin/sleep 8 &",
        );
        assert_eq!(claude::version(&quick).unwrap(), "2.1.360");
    }

    #[test]
    fn a_wrapper_script_found_on_its_own_is_never_taken_for_claude() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("nohome");
        for d in ["wrap", "bin"] {
            fs::create_dir_all(t.path().join(d)).unwrap();
        }
        // A wrapper first on PATH that starts a program the sandbox can't see.
        let wrapper = script(
            &t.path().join("wrap"),
            "claude",
            "exec /opt/elsewhere/claude \"$@\"",
        );
        let only_wrapper = t.path().join("wrap").into_os_string();
        let e = claude::locate(None, &home, Some(&only_wrapper)).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("is a script"), "{e}");
        assert!(e.contains("IGRIS_CLAUDE"), "{e}");
        assert!(
            e.contains(&wrapper.canonicalize().unwrap().display().to_string()),
            "{e}"
        );
        // The program further along PATH is the one taken.
        let real = program(&t.path().join("bin"), "claude");
        let both = std::env::join_paths([t.path().join("wrap"), t.path().join("bin")]).unwrap();
        assert_eq!(
            claude::locate(None, &home, Some(&both)).unwrap(),
            real.canonicalize().unwrap()
        );
        // Named explicitly, a script is the user's own choice.
        assert_eq!(
            claude::locate(Some(&wrapper), &home, Some(&both)).unwrap(),
            wrapper.canonicalize().unwrap()
        );
    }

    #[test]
    fn the_login_folder_is_claudes_own_default() {
        let home = Path::new("/h");
        assert_eq!(claude::login_folder(None, home), Path::new("/h/.claude"));
        assert_eq!(
            claude::login_folder(Some("/c".as_ref()), home),
            Path::new("/c")
        );
        assert_eq!(
            claude::login_folder(Some("".as_ref()), home),
            Path::new("/h/.claude")
        );
    }
}
