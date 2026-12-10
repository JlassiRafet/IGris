#![cfg(unix)] // the fake Herdr is a shell script
mod common;
use common::{FIXTURES, FakeHerdr};
use igris_core::config::Config;
use igris_core::herdr::Herdr;
use igris_core::judge::{Judge, JudgeError, Judgment, QUESTIONS};
use igris_core::orchestrate::{OrchError, Orchestrator, Report, Stage, Status, parse_verdict};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tmp(name: &str) -> PathBuf {
    igris_core::testdir::make(&format!("orc-{name}"))
}

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// A repo on `main` plus a worktree with one committed change (a.txt), like a builder would leave.
struct World {
    repo: PathBuf,
    wt: PathBuf,
    home: PathBuf,
    fake: FakeHerdr,
}

fn world(commit_change: bool) -> World {
    let root = tmp("w");
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("README.md"), "x").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let wt = root.join("wt");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch",
            wt.to_str().unwrap(),
        ],
    );
    if commit_change {
        fs::write(wt.join("a.txt"), "change").unwrap();
        git(&wt, &["add", "."]);
        git(&wt, &["commit", "-q", "-m", "work"]);
    }
    let fake = FakeHerdr::new();
    let created = fs::read_to_string(format!("{FIXTURES}/worktree-create.json"))
        .unwrap()
        .replace(
            "/home/user/.herdr/worktrees/repo/igris-fx1",
            wt.to_str().unwrap(),
        );
    fake.on_raw("worktree-create", &created);
    fake.on("pane-split", "pane-split.json");
    fake.on("agent-start", "agent-start-ok.json");
    fake.on("agent-prompt", "agent-prompt-ok.json");
    fake.on("agent-wait", "agent-wait-ok.json");
    fake.on_raw("agent-read-visible", "");
    fake.on("pane-run", "pane-run.json");
    fake.on("pane-wait-output", "pane-wait-output.json"); // exit 0
    fake.on("pane-read", "pane-read.txt");
    World {
        repo,
        wt,
        home: root.join("home"),
        fake,
    }
}

fn cfg() -> Config {
    let mut c = Config::default();
    c.checks.command = "true".into();
    c
}

impl World {
    fn orch<'a>(&self, cfg: &'a Config) -> Orchestrator<'a> {
        self.orch_with(cfg, None)
    }
    fn orch_with<'a>(&self, cfg: &'a Config, config_path: Option<PathBuf>) -> Orchestrator<'a> {
        Orchestrator {
            herdr: Herdr {
                bin: self.fake.bin(),
                machine: None,
            },
            cfg,
            home: self.home.clone(),
            config_path,
            judge: None,
        }
    }
    fn count(&self, a: &str, b: &str) -> usize {
        self.fake
            .calls()
            .iter()
            .filter(|c| c[0] == a && c[1] == b)
            .count()
    }
    fn decision_lines(&self) -> usize {
        fs::read_to_string(self.home.join("decisions.jsonl")).map_or(0, |t| t.lines().count())
    }
}

const APPROVE: &str = "The change looks right.\n@TAG@: APPROVE\n";

#[test]
fn checkpoint_survives_stop_after_worktree_create() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let snapshot = w.fake.dir.join("checkpoint.json");
    let side = format!(
        "cp {} {}",
        igris_core::herdr::sh_quote(&w.home.join("tasks/checkpoint.json").to_string_lossy()),
        igris_core::herdr::sh_quote(&snapshot.to_string_lossy())
    );
    let c = cfg();
    let mut o = w.orch(&c);
    o.herdr.bin = herdr_with_side_effect_on(&w, ("worktree", "create", "--cwd"), "", &side);
    let r = o
        .run_with_id(&w.repo, "add a dark mode toggle", false, Some("checkpoint"))
        .unwrap();

    let checkpoint: Report =
        serde_json::from_slice(&fs::read(snapshot).expect("report saved before worktree create"))
            .unwrap();
    assert_eq!(
        (checkpoint.status, checkpoint.stage),
        (Status::Running, Stage::Build)
    );
    assert!(checkpoint.workspace.is_empty());
    assert!(checkpoint.worktree.as_os_str().is_empty());
    assert_eq!(checkpoint.panes, Default::default());
    assert_eq!(checkpoint.reason, "Workspace setup incomplete");
    assert_eq!(
        checkpoint.next,
        "If the run has stopped, start a new igris run."
    );
    assert_eq!(r.status, Status::Done);
    assert!(r.reason.is_empty());
    assert_eq!(r.next, "igris merge checkpoint");
}

#[test]
fn worktree_create_error_records_failed() {
    let w = world(false);
    w.fake.fail_raw(
        "worktree-create",
        r#"{"error":{"code":"worktree_error","message":"\u001b[31mbranch already exists\u001b[0m"}}"#,
    );
    let c = cfg();
    let o = w.orch(&c);
    let err = o
        .run_with_id(
            &w.repo,
            "add a dark mode toggle",
            false,
            Some("create-error"),
        )
        .unwrap_err();
    let OrchError::Herdr(err) = err else {
        panic!("expected the original Herdr error, got {err}");
    };
    assert_eq!(err.code, "worktree_error");
    assert_eq!(err.message, "\u{1b}[31mbranch already exists\u{1b}[0m");

    let r = o.load("create-error").unwrap();
    assert!(
        r.approvals.is_empty(),
        "no start was used: {:?}",
        r.approvals
    );
    assert_eq!(r.status, Status::Failed);
    assert_eq!(
        r.reason,
        "herdr worktree_error: branch already exists (see `herdr status`; calls that change state are never retried automatically)"
    );
    assert_eq!(
        r.next,
        "Workspace setup failed and may have left a worktree or branch igris/create-error; start a new igris run. To clean up, remove any leftover worktree first (`git worktree list`), then run `git branch -D igris/create-error`."
    );
    assert_eq!(names(&events(&w, &r.id)), ["decided", "failed"]);
}

#[test]
fn supplied_run_id_is_used_and_existing_or_invalid_ids_are_refused() {
    let w = world(false);
    let c = cfg();
    let o = w.orch(&c);
    for id in ["", "../escape", "a.b", "é"] {
        assert!(
            o.run_with_id(&w.repo, "run the db migration", false, Some(id))
                .is_err()
        );
    }
    let report = o
        .run_with_id(&w.repo, "run the db migration", false, Some("parent_123-X"))
        .unwrap();
    assert_eq!(report.id, "parent_123-X");
    let path = w.home.join("tasks/parent_123-X.json");
    let before = fs::read(&path).unwrap();
    assert!(
        o.run_with_id(&w.repo, "run the db migration", false, Some("parent_123-X"))
            .is_err()
    );
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn a_long_run_id_from_home_still_names_agents_herdr_accepts() {
    // Home's ids used to give `ib-` + 32 characters, which Herdr refuses (32 at most).
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = w
        .orch(&cfg())
        .run_with_id(
            &w.repo,
            "add a login page",
            false,
            Some("t1796864263-000094f4000000000000000000e0b49c"),
        )
        .unwrap();
    assert_eq!(
        (r.status, r.stage),
        (Status::Done, Stage::Report),
        "{}",
        r.reason
    );
}

#[test]
fn happy_path_is_done_and_approved() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((r.status, r.stage), (Status::Done, Stage::Report));
    assert_eq!(r.verdict.as_deref(), Some("approve"));
    assert_eq!(r.checks.exit, Some(0));
    assert_eq!(r.files_changed, ["a.txt"]);
    assert!(r.next.contains("igris merge"), "{}", r.next);
    assert_eq!(w.count("agent", "start"), 2);
    let starts: Vec<_> = w
        .fake
        .calls()
        .into_iter()
        .filter(|c| c[1] == "start")
        .collect();
    assert!(starts[0].contains(&"claude".to_string()));
    assert!(
        starts[1]
            .windows(2)
            .any(|p| p == ["--sandbox", "read-only"]),
        "reviewer must be read-only: {:?}",
        starts[1]
    );
    assert!(
        w.fake
            .calls()
            .iter()
            .any(|c| c[1] == "run" && c[3].starts_with("sh -c "))
    );
    assert!(w.home.join("tasks").join(format!("{}.json", r.id)).exists());
    assert_eq!(
        w.decision_lines(),
        4 + 4 + 1,
        "initial and final decisions, plus the outcome"
    );
}

#[test]
fn changes_then_approve_costs_one_review_round() {
    let w = world(true);
    w.fake.queue_raw_ok(
        "agent-read",
        "@TAG@: CHANGES\nThe empty password is accepted.\n",
    );
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((r.status, r.rounds.review), (Status::Done, 1));
    let prompts: Vec<_> = w
        .fake
        .calls()
        .into_iter()
        .filter(|c| c[1] == "prompt")
        .collect();
    assert!(
        prompts
            .iter()
            .any(|p| p[2].starts_with("ib-") && p[3].contains("empty password is accepted")),
        "builder gets the findings"
    );
}

#[test]
fn a_risky_task_starts_nothing_until_approved() {
    let w = world(true);
    let c = cfg();
    let r = w
        .orch(&c)
        .run(&w.repo, "run the db migration", false)
        .unwrap();
    assert_eq!(r.status, Status::NeedsApproval);
    assert!(w.fake.calls().is_empty(), "no herdr call before approval");
    assert!(r.next.contains("--approved"));
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = w
        .orch(&c)
        .run(&w.repo, "run the db migration", true)
        .unwrap();
    assert_eq!(r.status, Status::Done);
}

#[test]
fn a_folder_trust_prompt_at_startup_is_reported_not_crashed() {
    let w = world(true);
    w.fake.fail("agent-start", "error-agent-not-ready.txt");
    w.fake.on("agent-read", "agent-read-blocked.txt");
    w.fake.on("agent-read-visible", "agent-read-blocked.txt");
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((r.status, r.stage), (Status::Blocked, Stage::Build));
    assert!(
        r.checks.tail.contains("trust this folder"),
        "{}",
        r.checks.tail
    );
    assert!(r.next.contains("igris continue"), "{}", r.next);
}

// The error code is from `herdr agent prompt --help`; the JSON shape copies the recorded
// `agent_blocked` fixture, so the message text is a stand-in, not a recording (#95).
const LIMIT_SCREEN: &str = "You've hit your usage limit. Try again at 7:56 PM.\n";

#[test]
fn a_prompt_herdr_reports_as_stalled_blocks_the_task_instead_of_leaving_it_running() {
    let w = world(true);
    w.fake
        .fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((r.status, r.stage), (Status::Blocked, Stage::Build));
    assert!(r.reason.contains("did not start working"), "{}", r.reason);
    assert!(r.reason.contains("usage limit"), "{}", r.reason);
    assert_eq!(r.pending, None, "a stall needs a pane check before a retry");
    assert!(r.next.contains("checks for a reply"), "{}", r.next);
    assert!(
        r.next.contains(&format!("igris continue {}", r.id)),
        "{}",
        r.next
    );
    let saved = w.orch(&c).load(&r.id).unwrap();
    assert_eq!(saved.status, Status::Blocked, "the saved report agrees");
}

#[test]
fn a_stall_saves_its_recovery_state_and_checks_the_visible_screen() {
    let w = world(true);
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let r = o.run(&w.repo, "add a login page", false).unwrap();
    let saved = o.load(&r.id).unwrap();

    assert_eq!(saved.status, Status::Blocked);
    assert_eq!(saved.waiting.as_deref(), Some("builder"));
    assert_eq!(saved.pending, None);
    assert!(saved.prompt_stalled);
    assert!(saved.reason.contains("did not start working"));
    assert!(
        w.fake
            .calls()
            .iter()
            .any(|call| call.iter().any(|arg| arg == "visible")),
        "stalls check the visible screen for an update prompt"
    );
}

#[test]
fn continue_after_a_stall_ignores_untagged_done_in_pane_output() {
    let w = world(true);
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "add a login page", false).unwrap();

    w.fake
        .queue_raw_ok("agent-read", "❯ Example response:\n  DONE\n● DONE\n");
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = o.resume(&first.id).unwrap();
    assert_eq!(r.status, Status::Done);
    assert_eq!(
        w.count("agent", "prompt"),
        3,
        "resend the build before review"
    );
}

#[test]
fn continue_after_a_stalled_prompt_sends_the_task_again() {
    let w = world(true);
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let first = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(first.status, Status::Blocked);
    w.fake
        .queue_raw_ok("agent-read", "You said to reply DONE.\n❯ DONE\n");
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = w.orch(&c).resume(&first.id).unwrap();
    assert_eq!(r.status, Status::Done);
    let cards = w
        .fake
        .calls()
        .iter()
        .filter(|c| c[1] == "prompt" && c.iter().any(|a| a.contains("Task: add a login page")))
        .count();
    assert_eq!(cards, 2, "the task card goes out again after the stall");
}

#[test]
fn continue_after_a_stalled_builder_prompt_uses_the_done_reply() {
    let w = world(true);
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((first.status, first.stage), (Status::Blocked, Stage::Build));

    let tag = first.build_tag.as_deref().unwrap();
    w.fake
        .queue_raw_ok("agent-read", &format!("● {tag}: DONE\n"));
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = o.resume(&first.id).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(
        w.count("agent", "prompt"),
        2,
        "one builder and one reviewer prompt"
    );
}

#[test]
fn continue_after_a_stalled_reviewer_prompt_uses_the_original_verdict() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(
        (first.status, first.stage),
        (Status::Blocked, Stage::Review)
    );

    let tag = first.review_tag.as_deref().unwrap();
    w.fake
        .on_raw("agent-read", &format!("{tag}: APPROVE the saved review\n"));
    let r = o.resume(&first.id).unwrap();
    assert_eq!(reviewer_prompts(&w), 1);
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(r.findings, "the saved review");
    assert_eq!(r.reviewed_sha, first.review_head);
    assert_eq!(r.checks.exit, Some(0));
}

#[test]
fn continue_does_not_trust_a_stalled_verdict_before_the_reviewer_settles() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();

    let tag = first.review_tag.as_deref().unwrap();
    w.fake.on_raw("agent-read", &format!("{tag}: APPROVE\n"));
    w.fake.queue_fail("agent-wait", "error-wait-timeout.txt");
    let still_working = o.resume(&first.id).unwrap();
    assert_eq!(
        (still_working.status, still_working.stage),
        (Status::Blocked, Stage::Review)
    );
    assert_eq!(still_working.reviewed_sha, None);
    assert_eq!(w.count("pane", "run"), 0);
    assert_eq!(reviewer_prompts(&w), 1);

    assert_eq!(o.resume(&first.id).unwrap().status, Status::Done);
    assert_eq!(reviewer_prompts(&w), 1);
}

#[test]
fn continue_after_a_stalled_reviewer_prompt_resends_if_the_head_moved() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(
        (first.status, first.stage),
        (Status::Blocked, Stage::Review)
    );

    git(&w.wt, &["commit", "--allow-empty", "-qm", "new head"]);
    w.fake.on_raw("agent-read", APPROVE);
    let r = o.resume(&first.id).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(reviewer_prompts(&w), 2);
    assert_ne!(r.review_tag, first.review_tag);
    assert_ne!(r.reviewed_sha, first.review_head);
    assert_eq!(r.rounds.review, 0);
}

#[test]
fn continue_resends_a_stalled_review_when_the_recovery_read_fails() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "add a login page", false).unwrap();
    assert!(first.prompt_stalled);

    w.fake.queue_fail("agent-read", "error-agent-missing.txt");
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = o.resume(&first.id).unwrap();
    assert_eq!(r.status, Status::Done);
    assert_eq!(reviewer_prompts(&w), 2);
    assert_ne!(r.review_tag, first.review_tag);
}

#[test]
fn a_pane_read_failure_after_a_fresh_review_prompt_is_reported() {
    let w = world(true);
    w.fake.queue_fail("agent-read", "error-agent-missing.txt");
    let err = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap_err();
    assert!(
        matches!(err, igris_core::orchestrate::OrchError::Herdr(e) if e.code == "agent_not_found")
    );
    assert_eq!(reviewer_prompts(&w), 1);
}

const CODEX_STARTING: &str = "GPT-6-Astra default\nWaiting for startup  · esc cancel\n";

#[test]
fn codex_startup_settles_before_the_review_prompt() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read-visible", CODEX_STARTING);
    w.fake.on_raw("agent-read-visible", "› ");
    w.fake.on_raw("agent-read", APPROVE);
    let c = cfg();
    let start = std::time::Instant::now();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(reviewer_prompts(&w), 1);
    assert!(start.elapsed() >= std::time::Duration::from_millis(2500));
}

#[test]
fn codex_startup_that_has_not_settled_blocks_without_sending_the_review_prompt() {
    let w = world(true);
    w.fake.on_raw("agent-read-visible", CODEX_STARTING);
    w.fake.on_raw("agent-read", APPROVE);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(
        (first.status, first.stage),
        (Status::Blocked, Stage::Review)
    );
    assert!(
        first.reason.contains("Waiting for startup"),
        "{}",
        first.reason
    );
    assert_eq!(reviewer_prompts(&w), 0);
    let events = igris_core::events::read(&w.home, &first.id).unwrap();
    let blocked: serde_json::Value = events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|event| event["event"] == "blocked")
        .unwrap();
    assert_eq!(blocked["reason"], first.reason);

    w.fake.on_raw("agent-read-visible", "› ");
    let r = o.resume(&first.id).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(reviewer_prompts(&w), 1);
}

/// Herdr 0.9.5 reports Codex 0.175 idle while its folder-trust dialog is up. A prompt sent then
/// starts with Esc ("esc back") and lands in Codex's Agent Command Center, so it must not be sent.
#[test]
fn an_idle_codex_showing_its_trust_dialog_blocks_before_the_review_prompt() {
    let w = world(true);
    let codex = fixture("codex-trust-root.txt");
    w.fake.on_raw("agent-read-visible", &codex);
    w.fake.on_raw("agent-read", APPROVE);
    let first = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(
        (first.status, first.waiting.as_deref()),
        (Status::Blocked, Some("reviewer"))
    );
    assert!(
        first.next.contains("Codex CLI asks to trust"),
        "{}",
        first.next
    );
    assert_eq!(reviewer_prompts(&w), 0);

    agent_get(&w, "agent-get-codex-blocked.json", true);
    dialog_then_ready(&w, &codex);
    let r = w.orch(&cfg()).resume_with(&first.id, true).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(keys_sent(&w), ["enter"]);
    assert_eq!(reviewer_prompts(&w), 1);
}

/// Codex 0.175's hooks review is another menu Herdr reports as idle. IGris does not know it, so it
/// asks the user and sends nothing, and `--yes` answers nothing.
#[test]
fn an_idle_codex_showing_any_menu_blocks_before_the_review_prompt() {
    let w = world(true);
    let hooks = fixture("codex-hooks.txt");
    w.fake.on_raw("agent-read-visible", &hooks);
    w.fake.on_raw("agent-read", APPROVE);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(
        (first.status, first.waiting.as_deref()),
        (Status::Blocked, Some("reviewer"))
    );
    assert!(first.next.contains("key presses"), "{}", first.next);
    assert_eq!(reviewer_prompts(&w), 0);
    agent_get(&w, "agent-get-codex-blocked.json", true);
    w.fake.on_raw("agent-send-keys", KEYS_OK);
    let r = o.resume_with(&first.id, true).unwrap();
    assert_eq!(r.status, Status::Blocked);
    assert!(keys_sent(&w).is_empty());
    assert_eq!(reviewer_prompts(&w), 0);
}

/// The same after `Waiting for startup` clears: the dialog can be what replaces it.
#[test]
fn a_codex_trust_dialog_after_startup_blocks_before_the_review_prompt() {
    let w = world(true);
    let codex = fixture("codex-trust-root.txt");
    w.fake.queue_raw_ok("agent-read-visible", CODEX_STARTING);
    w.fake.on_raw("agent-read-visible", &codex);
    w.fake.on_raw("agent-read", APPROVE);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(
        (r.status, r.waiting.as_deref()),
        (Status::Blocked, Some("reviewer"))
    );
    assert!(r.next.contains("Codex CLI asks to trust"), "{}", r.next);
    assert_eq!(reviewer_prompts(&w), 0);
}

#[test]
fn continue_checks_the_codex_reviewer_pane_after_config_changes_to_claude() {
    let w = world(true);
    w.fake.on_raw("agent-read-visible", CODEX_STARTING);
    let started = cfg();
    let first = w
        .orch(&started)
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(
        (first.status, first.stage),
        (Status::Blocked, Stage::Review)
    );

    w.fake.on_raw(
        "agent-get",
        &format!(
            r#"{{"result":{{"agent":{{"agent":"codex","cwd":{},"pane_id":"w2:p2"}}}}}}"#,
            serde_json::to_string(&w.wt).unwrap()
        ),
    );
    let mut changed = cfg();
    changed.agents.reviewer = "claude".into();
    w.fake.on_raw("agent-read", APPROVE);
    let o = w.orch(&changed);
    let r = o.resume(&first.id).unwrap();
    assert_eq!((r.status, r.stage), (Status::Blocked, Stage::Review));
    assert!(r.reason.contains("Waiting for startup"));
    assert_eq!(reviewer_prompts(&w), 0);

    w.fake.on_raw("agent-read-visible", "› ");
    assert_eq!(o.resume(&first.id).unwrap().status, Status::Done);
    assert_eq!(reviewer_prompts(&w), 1);
}

#[test]
fn continue_delivers_a_review_fix_that_builder_startup_blocked() {
    let w = world(true);
    let mut c = cfg();
    c.agents.builder = "codex".into();
    c.agents.reviewer = "claude".into();
    c.policy.max_review_rounds = 1;
    w.fake.queue_raw_ok("agent-read-visible", "› ");
    w.fake.on_raw("agent-read-visible", CODEX_STARTING);
    const FINDING: &str = "Handle an empty cart.";
    w.fake
        .queue_raw_ok("agent-read", &format!("@TAG@: CHANGES\n{FINDING}\n"));
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    assert_eq!(
        (first.status, first.stage),
        (Status::Blocked, Stage::Review)
    );
    assert_eq!(w.count("agent", "prompt"), 2);

    w.fake.on_raw("agent-read-visible", "› ");
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = o.resume(&first.id).unwrap();
    assert_eq!((r.status, r.rounds.review), (Status::Done, 1));
    let prompts: Vec<_> = w
        .fake
        .calls()
        .into_iter()
        .filter(|call| call[1] == "prompt")
        .collect();
    assert!(
        prompts[2][2].starts_with("ib-") && prompts[2][3].contains(FINDING),
        "deliver the original fix before asking for another review"
    );
}

#[test]
fn continue_uses_a_late_tagged_fix_reply_without_resending() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake
        .queue_raw_ok("agent-read", "@TAG@: CHANGES\nHandle an empty cart.\n");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    assert!(first.prompt_stalled);
    assert!(first.fix_prompt.is_some());

    let calls = w.fake.calls();
    let request = calls.iter().rfind(|call| call[1] == "prompt").unwrap();
    let tag = request[3]
        .split_whitespace()
        .find_map(|word| word.strip_suffix(':').filter(|tag| tag.starts_with("FIX-")))
        .unwrap();
    w.fake
        .queue_raw_ok("agent-read", &format!("● {tag}: DONE\n"));
    w.fake.on_raw("agent-read", APPROVE);
    let r = o.resume(&first.id).unwrap();
    assert_eq!((r.status, r.rounds.review), (Status::Done, 1));
    assert_eq!(r.fix_prompt, None);
    assert_eq!(w.count("agent", "prompt"), 4, "one fix prompt total");
}

#[test]
fn continue_repeats_review_when_an_unsent_fix_targets_an_old_head() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-not-ready.txt");
    w.fake
        .queue_raw_ok("agent-read", "@TAG@: CHANGES\nOld finding.\n");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    assert_eq!(
        (first.status, first.stage),
        (Status::Blocked, Stage::Review)
    );
    assert_eq!(first.pending, None);
    assert!(!first.prompt_stalled);

    git(&w.wt, &["commit", "--allow-empty", "-qm", "new head"]);
    w.fake.on_raw("agent-read", APPROVE);
    let r = o.resume(&first.id).unwrap();
    assert_eq!((r.status, r.rounds.review), (Status::Done, 0));
    assert_eq!(reviewer_prompts(&w), 2);
    assert_eq!(w.count("agent", "prompt"), 4, "no stale fix was delivered");
    assert_ne!(r.reviewed_sha, first.review_head);
}

#[test]
fn continue_rechecks_an_unsent_fix_and_skips_it_if_checks_now_pass() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-not-ready.txt");
    w.fake.queue_raw_ok("agent-read", APPROVE);
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    w.fake.queue_raw_ok("pane-wait-output", RED);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    assert_eq!(
        (first.status, first.stage),
        (Status::Blocked, Stage::Checks)
    );
    assert_eq!(first.pending, None);
    assert!(!first.prompt_stalled);

    let r = o.resume(&first.id).unwrap();
    assert_eq!((r.status, r.rounds.fix), (Status::Done, 0));
    assert_eq!(w.count("pane", "run"), 2);
    assert_eq!(w.count("agent", "prompt"), 3, "no stale fix was delivered");
}

#[test]
fn continue_delivers_a_check_fix_that_builder_startup_blocked() {
    let w = world(true);
    let mut c = cfg();
    c.agents.builder = "codex".into();
    c.agents.reviewer = "claude".into();
    c.policy.max_fix_rounds = 1;
    w.fake.queue_raw_ok("agent-read-visible", "› ");
    w.fake.on_raw("agent-read-visible", CODEX_STARTING);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    w.fake
        .queue_raw_ok("pane-wait-output", RED)
        .queue_raw_ok("pane-wait-output", RED)
        .queue_raw_ok("pane-wait-output", RED);
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    assert_eq!(
        (first.status, first.stage),
        (Status::Blocked, Stage::Checks)
    );
    assert_eq!(w.count("agent", "prompt"), 2);

    w.fake.on_raw("agent-read-visible", "› ");
    let r = o.resume(&first.id).unwrap();
    assert_eq!((r.status, r.rounds.fix), (Status::Failed, 1));
    let calls = w.fake.calls();
    let prompts: Vec<_> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call[1] == "prompt")
        .collect();
    assert_eq!(prompts.len(), 3);
    let (fix_index, fix) = prompts[2];
    assert!(fix[2].starts_with("ib-") && fix[3].contains("failed with exit 1"));
    assert_eq!(
        calls[..fix_index]
            .iter()
            .filter(|call| call[1] == "run")
            .count(),
        2
    );
}

#[test]
fn codex_startup_on_continue_keeps_the_stalled_review_tag() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(
        (first.status, first.stage),
        (Status::Blocked, Stage::Review)
    );

    w.fake.on_raw("agent-read-visible", CODEX_STARTING);
    let still_starting = o.resume(&first.id).unwrap();
    assert_eq!(still_starting.status, Status::Blocked);
    assert_eq!(still_starting.review_tag, first.review_tag);

    w.fake.on_raw("agent-read-visible", "› ");
    let tag = first.review_tag.as_deref().unwrap();
    w.fake.on_raw("agent-read", &format!("{tag}: APPROVE\n"));
    let r = o.resume(&first.id).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(reviewer_prompts(&w), 1);
}

fn blocked_run(w: &World, c: &Config, config: Option<&str>) -> igris_core::orchestrate::Report {
    w.fake.fail("agent-start", "error-agent-not-ready.txt");
    w.fake.on_raw("agent-read", UNKNOWN_DIALOG); // not a recorded dialog: the plain next line
    w.orch_with(c, config.map(PathBuf::from))
        .run(&w.repo, "add a login page", false)
        .unwrap()
}

#[test]
fn blocked_next_line_repeats_the_config_path() {
    let w = world(true);
    let r = blocked_run(&w, &cfg(), Some("/cfg/solo.toml"));
    assert_eq!(r.status, Status::Blocked);
    assert!(
        r.next.ends_with(&format!(
            "`igris continue {} --config '/cfg/solo.toml'`",
            r.id
        )),
        "{}",
        r.next
    );
}

#[test]
fn the_yes_sentence_repeats_the_config_path_before_the_flag() {
    let w = world(true);
    w.fake.fail("agent-start", "error-agent-not-ready.txt");
    w.fake.on("agent-read", "agent-read-blocked.txt");
    w.fake.on("agent-read-visible", "agent-read-blocked.txt");
    let r = w
        .orch_with(&cfg(), Some(PathBuf::from("/cfg/solo.toml")))
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert!(
        r.next.ends_with(&format!(
            "igris continue {} --config '/cfg/solo.toml' --yes`",
            r.id
        )),
        "{}",
        r.next
    );
}

#[test]
fn a_run_without_a_config_prints_the_plain_continue_command() {
    let w = world(true);
    let r = blocked_run(&w, &cfg(), None);
    assert!(
        r.next.ends_with(&format!("`igris continue {}`", r.id)),
        "{}",
        r.next
    );
}

#[test]
fn needs_approval_next_line_repeats_the_config_path() {
    let w = world(true);
    let c = cfg();
    let r = w
        .orch_with(&c, Some(PathBuf::from("/cfg/solo.toml")))
        .run(&w.repo, "run the db migration", false)
        .unwrap();
    assert_eq!(r.status, Status::NeedsApproval);
    assert!(r.next.contains("--approved"), "{}", r.next);
    assert!(r.next.contains("--config '/cfg/solo.toml'"), "{}", r.next);
}

#[test]
fn a_config_path_with_a_space_or_a_quote_is_quoted_for_the_shell() {
    let w = world(true);
    let r = blocked_run(&w, &cfg(), Some("/my dir/it's.toml"));
    assert!(
        r.next.contains(r"--config '/my dir/it'\''s.toml'"),
        "{}",
        r.next
    );
}

#[test]
fn a_report_saved_by_rc2_still_loads() {
    let w = world(true);
    let r = blocked_run(&w, &cfg(), Some("/cfg/solo.toml"));
    let mut v = serde_json::to_value(&r).unwrap();
    for k in ["config", "waiting", "reviewed_by"] {
        v.as_object_mut().unwrap().remove(k);
    }
    let old: igris_core::orchestrate::Report = serde_json::from_value(v).unwrap();
    assert_eq!(old.id, r.id);
}

#[test]
fn resume_picks_up_a_blocked_run_without_creating_a_second_worktree() {
    let w = world(true);
    w.fake.fail("agent-start", "error-agent-not-ready.txt");
    w.fake.on("agent-read", "agent-read-blocked.txt");
    w.fake.on("agent-read-visible", "agent-read-blocked.txt");
    let c = cfg();
    let o = w.orch(&c);
    let r = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(r.status, Status::Blocked);
    // The user trusts the folder in Herdr; the builder is now ready and the reviewer approves.
    w.fake.on("agent-start", "agent-start-ok.json");
    w.fake.on_raw("agent-read", APPROVE);
    let r = o.resume(&r.id).unwrap();
    assert_eq!(r.status, Status::Done);
    assert_eq!(w.count("worktree", "create"), 1);
}

#[test]
fn a_reviewer_that_never_answers_shows_what_its_pane_says() {
    // A usage limit looks like this from outside: the reviewer prints a notice and no verdict.
    let w = world(true);
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((r.status, r.stage), (Status::Failed, Stage::Review));
    assert!(r.reason.contains("no verdict"), "{}", r.reason);
    assert!(
        r.reason.contains("usage limit"),
        "the reason hides what the pane said: {}",
        r.reason
    );
}

#[test]
fn a_missing_verdict_is_asked_for_once_then_fails() {
    let w = world(true);
    w.fake
        .on_raw("agent-read", "I looked at it and it seems fine.\n");
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((r.status, r.stage), (Status::Failed, Stage::Review));
    assert!(r.reason.contains("no verdict"), "{}", r.reason);
    let reviewer_prompts = w
        .fake
        .calls()
        .iter()
        .filter(|c| c[1] == "prompt" && c[2].starts_with("ir-"))
        .count();
    assert_eq!(reviewer_prompts, 2, "one review, one re-ask");
}

#[test]
fn a_check_that_hangs_fails_with_the_output_tail_and_leaves_the_pane() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    w.fake.fail("pane-wait-output", "error-wait-timeout.txt");
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((r.status, r.stage), (Status::Failed, Stage::Checks));
    assert_eq!(r.checks.exit, None);
    assert!(
        r.reason.contains("timed out") && r.checks.tail.contains("hello"),
        "{} / {}",
        r.reason,
        r.checks.tail
    );
    assert_eq!(w.count("pane", "close"), 0);
}

#[test]
fn failing_checks_are_fixed_by_the_builder_twice_then_give_up() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let red = r#"{"id":"x","result":{"matched_line":"IGRIS_EXIT_ab=1","type":"output_matched"}}"#;
    for _ in 0..3 {
        w.fake.queue_raw_ok("pane-wait-output", red);
    }
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(
        (r.status, r.stage, r.rounds.fix),
        (Status::Failed, Stage::Checks, 2)
    );
    assert!(r.reason.contains("exit 1"), "{}", r.reason);
    assert_eq!(
        w.count("pane", "wait-output"),
        3,
        "first run plus two re-runs"
    );
}

#[test]
fn a_builder_that_changed_nothing_fails() {
    let w = world(false);
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((r.status, r.stage), (Status::Failed, Stage::Build));
    assert!(r.reason.contains("no changes"), "{}", r.reason);
}

#[test]
fn a_builder_that_leaves_uncommitted_work_is_asked_once_then_fails() {
    let w = world(true);
    fs::write(w.wt.join("b.txt"), "left behind").unwrap();
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((r.status, r.stage), (Status::Failed, Stage::Build));
    assert!(r.reason.contains("uncommitted"), "{}", r.reason);
    let builder_prompts = w
        .fake
        .calls()
        .iter()
        .filter(|c| c[1] == "prompt" && c[2].starts_with("ib-"))
        .count();
    assert_eq!(builder_prompts, 2, "the task, then one ask to commit");
    assert!(r.reason.contains("?? b.txt"), "{}", r.reason);
    let nudge = w
        .fake
        .calls()
        .into_iter()
        .filter(|c| c[1] == "prompt" && c[2].starts_with("ib-"))
        .nth(1)
        .unwrap();
    assert!(nudge[3].contains("?? b.txt"), "{}", nudge[3]);
    assert!(nudge[3].contains(".gitignore"), "{}", nudge[3]);
}

#[test]
fn dirty_files_names_a_file_with_a_space_and_non_ascii_characters() {
    let w = world(true);
    fs::write(w.wt.join("my file é.txt"), "x").unwrap();
    fs::write(w.wt.join("a.txt"), "changed").unwrap();
    let files = igris_core::git::dirty_files(&w.wt).unwrap();
    assert_eq!(files, [" M a.txt", "?? my file é.txt"]);
}

#[test]
fn more_than_ten_leftover_files_are_summarised() {
    let w = world(true);
    for i in 1..=12 {
        fs::write(w.wt.join(format!("f{i:02}.txt")), "x").unwrap();
    }
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(r.status, Status::Failed);
    assert!(r.reason.contains("?? f01.txt"), "{}", r.reason);
    assert!(r.reason.contains("?? f10.txt"), "{}", r.reason);
    assert!(!r.reason.contains("f11.txt"), "{}", r.reason);
    assert!(r.reason.ends_with("and 2 more"), "{}", r.reason);
}

#[test]
fn parse_verdict_takes_the_last_matching_line_and_ignores_the_echoed_instruction() {
    let tag = "VERDICT-ab12";
    let text = "❯ Finish your reply with one line that starts with VERDICT-ab12: and then APPROVE or CHANGES.\n\
                ⏺ Two problems.\nVERDICT-ab12: CHANGES\n- no input check\n- no test\n";
    let (v, findings) = parse_verdict(text, tag);
    assert_eq!(v.map(|v| v.as_str()), Some("changes"));
    assert_eq!(findings, "- no input check\n- no test");
    assert!(parse_verdict("nothing here", tag).0.is_none());
    // a verdict from an earlier round (different tag) must not count
    assert!(parse_verdict("VERDICT-0000: APPROVE\n", tag).0.is_none());
    let (v, _) = parse_verdict("VERDICT-ab12: CHANGES\nVERDICT-ab12: APPROVE\n", tag);
    assert_eq!(v.map(|v| v.as_str()), Some("approve"));
}

#[test]
fn parse_verdict_drops_the_agents_screen_chrome_after_the_findings() {
    let tag = "VERDICT-ab12";
    // Codex: a tip, the "Worked for" line, the empty prompt box and its footer.
    let codex = "VERDICT-ab12: CHANGES — no input check\n- no test for it\n  └ Tip: Use /status to see the model\n\n  Worked for 18s • 9:54 AM\n\n\n› Ask Codex to do anything\n\n  GPT-6-Luna medium · ~/.herdr/worktrees/x · Review the\n  changes on this branch\n  ← for agents · ? for shortcuts\n";
    let (v, findings) = parse_verdict(codex, tag);
    assert_eq!(v.map(|v| v.as_str()), Some("changes"));
    assert_eq!(findings, "— no input check\n- no test for it");
    // An approval carries no findings, only chrome.
    let (v, findings) = parse_verdict(
        "VERDICT-ab12: APPROVE\n\n  Worked for 20s • 9:56 AM\n\n› Ask Codex to do anything\n",
        tag,
    );
    assert_eq!(v.map(|v| v.as_str()), Some("approve"));
    assert_eq!(findings, "");
    // Claude Code: the "Churned for" line and the prompt.
    let (_, findings) = parse_verdict(
        "VERDICT-ab12: CHANGES\n- Missing check for empty input\n\n✻ Churned for 2m 58s · done 9:18 AM\n\n❯ \n",
        tag,
    );
    assert_eq!(findings, "- Missing check for empty input");
    // A duration with no timestamp after it is chrome too.
    let (_, findings) = parse_verdict("VERDICT-ab12: APPROVE\n✻ Churned for 7m 50s\n❯ \n", tag);
    assert_eq!(findings, "");
    // A finding that only looks like a timer header stays, and so does everything after it.
    let (_, findings) = parse_verdict(
        "VERDICT-ab12: CHANGES\n- Blocks for 5s · on every call\n1. Retries for 3s\n- no test\n",
        tag,
    );
    assert_eq!(
        findings,
        "- Blocks for 5s · on every call\n1. Retries for 3s\n- no test"
    );
}

#[test]
fn parse_verdict_drops_a_failed_hook_line_after_the_findings() {
    let tag = "VERDICT-ab12";
    // Codex 0.171.0 on Windows, a Stop hook in the user's own settings (#159).
    let hook = "• Hook failed\n  └ hook returned invalid stop hook JSON output\n";
    let (v, findings) = parse_verdict(&format!("• VERDICT-ab12: APPROVE\n\n{hook}"), tag);
    assert_eq!(v.map(|v| v.as_str()), Some("approve"));
    assert_eq!(findings, "");
    let (_, findings) = parse_verdict(
        &format!("VERDICT-ab12: CHANGES\n- no input check\n{hook}\n  Worked for 9s\n"),
        tag,
    );
    assert_eq!(findings, "- no input check");
    // Findings after the hook pair are kept.
    let (_, findings) = parse_verdict(&format!("VERDICT-ab12: CHANGES\n- a\n{hook}- b\n"), tag);
    assert_eq!(findings, "- a\n- b");
    // A finding that only mentions a failed hook stays.
    let (_, findings) = parse_verdict("VERDICT-ab12: CHANGES\n- Hook failed is not logged\n", tag);
    assert_eq!(findings, "- Hook failed is not logged");
    // The header alone, with no `└` detail line after it, is the reviewer's own finding.
    let (_, findings) = parse_verdict("VERDICT-ab12: CHANGES\n• Hook failed\n- no test\n", tag);
    assert_eq!(findings, "• Hook failed\n- no test");
    // A `└ Tip:` line under the header is screen chrome, not hook detail: reading stops there.
    let (_, findings) = parse_verdict(
        "VERDICT-ab12: CHANGES\n- a\n• Hook failed\n  └ Tip: Use /status\nmore pane text\n",
        tag,
    );
    assert_eq!(findings, "- a\n• Hook failed");
}

#[test]
fn a_blocked_reviewer_uses_the_visible_screen_when_scrollback_is_empty() {
    let w = world(true);
    w.fake.queue_ok("agent-start", "agent-start-ok.json");
    w.fake
        .queue_fail("agent-start", "error-agent-not-ready.txt");
    w.fake.on_raw("agent-read", UNKNOWN_DIALOG);
    w.fake.on_raw("agent-read-visible", UNKNOWN_DIALOG);
    let c = cfg();
    let mut o = w.orch(&c);
    o.herdr.bin = herdr_with_side_effect_on(
        &w,
        ("agent", "read", "ir-*"),
        "--source",
        "if [ \"$5\" = recent-unwrapped ]; then exit 0; fi",
    );
    let r = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!((r.status, r.stage), (Status::Blocked, Stage::Review));
    assert!(
        r.reason.contains("; on screen: Do you want to run"),
        "{}",
        r.reason
    );
    assert_eq!(r.checks.tail, UNKNOWN_DIALOG);
}

#[test]
fn a_blocked_reviewer_reads_its_pane_when_the_agent_read_fails() {
    let w = world(true);
    w.fake.queue_ok("agent-start", "agent-start-ok.json");
    w.fake
        .queue_fail("agent-start", "error-agent-not-ready.txt");
    w.fake.fail("agent-read", "error-pane-missing.txt");
    w.fake.on_raw("pane-read", UNKNOWN_DIALOG);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!((r.status, r.stage), (Status::Blocked, Stage::Review));
    assert!(
        r.reason.contains("; on screen: Do you want to run"),
        "{}",
        r.reason
    );
    let pane = r.panes.reviewer.unwrap();
    assert!(w.fake.calls().iter().any(|call| {
        call.iter()
            .map(String::as_str)
            .take(5)
            .eq(["pane", "read", &pane, "--source", "visible"])
    }));
}

#[test]
fn a_pane_read_can_identify_a_visible_codex_update() {
    let w = world(true);
    w.fake.queue_ok("agent-start", "agent-start-ok.json");
    w.fake
        .queue_fail("agent-start", "error-agent-not-ready.txt");
    w.fake.fail("agent-read", "error-pane-missing.txt");
    w.fake.on("pane-read", "codex-update.txt");
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert!(r.reason.contains("Codex asks to update"), "{}", r.reason);
    assert!(r.next.contains("pick Skip"), "{}", r.next);
}

#[test]
fn a_stalled_reviewer_with_the_codex_update_menu_gets_update_guidance() {
    let w = world(true);
    w.fake.queue_ok("agent-prompt", "agent-prompt-ok.json");
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on("agent-read", "codex-update.txt");
    w.fake.on("agent-read-visible", "codex-update.txt");
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!((r.status, r.stage), (Status::Blocked, Stage::Review));
    assert_eq!(r.pending, None);
    assert!(r.reason.contains("Codex asks to update"), "{}", r.reason);
    assert!(r.next.contains("pick Skip in its pane"), "{}", r.next);
    assert!(keys_sent(&w).is_empty());
}

#[test]
fn an_old_codex_update_in_scrollback_is_not_a_current_prompt() {
    let w = world(true);
    w.fake.queue_ok("agent-start", "agent-start-ok.json");
    w.fake
        .queue_fail("agent-start", "error-agent-not-ready.txt");
    w.fake.on("agent-read", "codex-update.txt");
    w.fake.on_raw("agent-read-visible", UNKNOWN_DIALOG);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!((r.status, r.stage), (Status::Blocked, Stage::Review));
    assert!(!r.reason.contains("asks to update"), "{}", r.reason);
    assert!(r.checks.tail.contains("Update available"));
}

#[test]
fn a_codex_update_prompt_is_reported_as_codex_with_the_screen() {
    let w = world(true);
    w.fake.queue_ok("agent-start", "agent-start-ok.json"); // the builder starts
    w.fake
        .queue_fail("agent-start", "error-agent-not-ready.txt"); // the reviewer is blocked
    w.fake.on("agent-get", "agent-get-codex-blocked.json");
    w.fake.on("agent-read", "codex-update.txt");
    w.fake.on("agent-read-visible", "codex-update.txt");
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!((r.status, r.stage), (Status::Blocked, Stage::Review));
    assert!(r.reason.contains("reviewer (codex)"), "{}", r.reason);
    assert!(
        r.reason.contains("Codex asks to update; on screen:"),
        "{}",
        r.reason
    );
    assert!(r.reason.contains("Update now"), "{}", r.reason);
    assert!(!r.reason.contains("Claude Code"), "{}", r.reason);
    assert_eq!(
        r.next,
        format!(
            "Codex asks to update; pick Skip in its pane, or update it yourself, then run `igris continue {}`",
            r.id
        )
    );
    assert!(keys_sent(&w).is_empty());
}

#[test]
fn a_claude_trust_prompt_names_claude_and_quotes_the_dialog() {
    let w = world(true);
    w.fake.fail("agent-start", "error-agent-not-ready.txt");
    w.fake.on("agent-get", "agent-get-blocked.json");
    w.fake.on("agent-read", "agent-read-blocked.txt");
    w.fake.on("agent-read-visible", "agent-read-blocked.txt");
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(r.status, Status::Blocked);
    assert!(r.reason.contains("builder (claude)"), "{}", r.reason);
    assert!(r.reason.contains("trust"), "{}", r.reason);
}

#[test]
fn the_configured_agent_is_named_when_herdr_cannot_say() {
    let w = world(true);
    w.fake.fail("agent-start", "error-agent-not-ready.txt");
    // No agent-get fixture: the call fails.
    w.fake.on("agent-read", "agent-read-blocked.txt");
    w.fake.on("agent-read-visible", "agent-read-blocked.txt");
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(r.status, Status::Blocked);
    assert!(r.reason.contains("builder (claude)"), "{}", r.reason);
}

#[test]
fn the_reason_never_holds_escape_sequences_or_long_lines() {
    let screen = format!(
        "\x1b[31mred\x1b[0m before\n{}\nline a\nline b\nline c\nline d\nline e\nline f\n",
        "x".repeat(400)
    );
    let out = igris_core::orchestrate::sanitize(&screen);
    assert!(!out.contains('\x1b') && !out.contains("[31m"), "{out:?}");
    assert!(out.split(" / ").count() <= 5, "{out:?}");
    assert!(
        out.split(" / ").all(|l| l.chars().count() <= 160),
        "{out:?}"
    );
    assert!(out.ends_with("line f"), "{out:?}");
    assert_eq!(igris_core::orchestrate::sanitize("\n  \n"), "");
}

#[test]
fn an_escape_sequence_left_open_at_a_line_end_hides_the_next_line_too() {
    let out = igris_core::orchestrate::sanitize("\x1b]0;hidden\nstill hidden\x07\nUpdate now");
    assert_eq!(out, "Update now");
}

#[test]
fn a_solo_run_says_the_same_agent_reviewed() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let mut c = cfg();
    c.agents.builder = "claude".into();
    c.agents.reviewer = "claude".into();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(r.status, Status::Done);
    assert_eq!(
        r.reviewed_by.as_deref(),
        Some("claude (same agent, new session)")
    );
}

#[test]
fn two_agents_name_the_reviewer_only_and_the_report_json_carries_it() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(r.reviewed_by.as_deref(), Some("codex"));
    assert_eq!(serde_json::to_value(&r).unwrap()["reviewed_by"], "codex");
}

#[test]
fn a_resume_with_a_changed_config_keeps_the_reviewer_that_started() {
    let w = world(true);
    w.fake.queue_ok("agent-start", "agent-start-ok.json"); // the builder
    w.fake
        .queue_fail("agent-start", "error-agent-not-ready.txt"); // the codex reviewer is blocked
    w.fake.on("agent-read", "agent-read-blocked.txt");
    w.fake.on("agent-read-visible", "agent-read-blocked.txt");
    let started = cfg(); // builder claude, reviewer codex
    let r = w
        .orch(&started)
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!((r.status, r.stage), (Status::Blocked, Stage::Review));
    // The config now names another reviewer; the pane that was started is still codex's.
    let mut changed = cfg();
    changed.agents.builder = "claude".into();
    changed.agents.reviewer = "claude".into();
    w.fake.on("agent-start", "agent-start-ok.json");
    w.fake.on_raw("agent-read", APPROVE);
    let r = w.orch(&changed).resume(&r.id).unwrap();
    assert_eq!(r.status, Status::Done);
    assert_eq!(r.reviewed_by.as_deref(), Some("codex"));
}

// ---- `continue --yes`: answering a recorded folder-trust dialog ----

const KEYS_OK: &str = r#"{"id":"cli:agent:send-keys","result":{"type":"ok"}}"#;
const UNKNOWN_DIALOG: &str = "Do you want to run `rm -rf build`?\n❯ 1. Yes\n  2. No\n";

fn fixture(name: &str) -> String {
    fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap()
}

/// Herdr's answer for `agent get`; `same_folder` puts the pane in the task's own worktree.
fn agent_get(w: &World, name: &str, same_folder: bool) {
    let text = fixture(name);
    let text = if same_folder {
        text.replace(
            "/home/user/.herdr/worktrees/repo/igris-fx1",
            w.wt.to_str().unwrap(),
        )
    } else {
        text
    };
    w.fake.on_raw("agent-get", &text);
}

fn keys_sent(w: &World) -> Vec<String> {
    w.fake
        .calls()
        .into_iter()
        .filter(|c| c[1] == "send-keys")
        .map(|c| c[3].clone())
        .collect()
}

/// The builder (Claude) stops at startup on the given screen.
fn builder_blocked(w: &World, screen: &str, same_folder: bool) -> igris_core::orchestrate::Report {
    w.fake.fail("agent-start", "error-agent-not-ready.txt");
    w.fake.on_raw("agent-read", screen);
    w.fake.on_raw("agent-read-visible", screen);
    agent_get(w, "agent-get-blocked.json", same_folder);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(
        (r.status, r.waiting.as_deref()),
        (Status::Blocked, Some("builder"))
    );
    r
}

/// The reviewer (Codex) stops at startup on the given screen.
fn reviewer_blocked(w: &World, screen: &str) -> igris_core::orchestrate::Report {
    w.fake.queue_ok("agent-start", "agent-start-ok.json");
    w.fake
        .queue_fail("agent-start", "error-agent-not-ready.txt");
    w.fake.on_raw("agent-read", screen);
    w.fake.on_raw("agent-read-visible", screen);
    agent_get(w, "agent-get-codex-blocked.json", true);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(
        (r.status, r.waiting.as_deref()),
        (Status::Blocked, Some("reviewer"))
    );
    r
}

fn dialog_then_ready(w: &World, dialog: &str) {
    w.fake.on("agent-start", "agent-start-ok.json");
    w.fake.on_raw("agent-send-keys", KEYS_OK);
    w.fake.queue_raw_ok("agent-read-visible", dialog); // the screen before the keys
    w.fake.on_raw("agent-read-visible", ""); // after the keys
    w.fake.on_raw("agent-read", APPROVE);
}

#[test]
fn a_matched_dialog_gets_a_sentence_built_from_fixed_fields() {
    let w = world(true);
    let r = builder_blocked(&w, &fixture("agent-read-blocked.txt"), true);
    assert!(r.next.contains("Claude Code asks to trust"), "{}", r.next);
    assert!(r.next.contains(w.wt.to_str().unwrap()), "{}", r.next);
    assert!(
        r.next.contains(&format!("igris continue {} --yes", r.id)),
        "{}",
        r.next
    );
}

#[test]
fn yes_presses_down_then_enter_for_a_claude_trust_dialog() {
    let w = world(true);
    let claude = fixture("agent-read-blocked.txt");
    let r = builder_blocked(&w, &claude, true);
    dialog_then_ready(&w, &claude);
    let r = w.orch(&cfg()).resume_with(&r.id, true).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(keys_sent(&w), ["down", "enter"]);
}

#[test]
fn yes_presses_enter_for_codex_and_the_sentence_names_the_repository_root() {
    let w = world(true);
    let codex = fixture("codex-trust-root.txt");
    let r = reviewer_blocked(&w, &codex);
    assert!(
        r.next
            .contains("Codex CLI asks to trust the repository root"),
        "{}",
        r.next
    );
    assert!(r.next.contains(w.repo.to_str().unwrap()), "{}", r.next);
    dialog_then_ready(&w, &codex);
    let r = w.orch(&cfg()).resume_with(&r.id, true).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(keys_sent(&w), ["enter"]);
}

#[test]
fn yes_skips_a_codex_update_prompt() {
    let w = world(true);
    let update = fixture("codex-update.txt");
    let r = reviewer_blocked(&w, &update);
    dialog_then_ready(&w, &update);
    let r = w.orch(&cfg()).resume_with(&r.id, true).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(keys_sent(&w), ["down", "enter"]);
}

#[test]
fn yes_refuses_an_update_menu_followed_by_another_question() {
    let w = world(true);
    let screen = format!("{}\n{}", fixture("codex-update.txt"), UNKNOWN_DIALOG);
    let r = reviewer_blocked(&w, &screen);
    w.fake.on_raw("agent-send-keys", KEYS_OK);
    let r = w.orch(&cfg()).resume_with(&r.id, true).unwrap();
    assert_eq!(r.status, Status::Blocked);
    assert!(keys_sent(&w).is_empty());
}

#[test]
fn yes_refuses_update_when_skip_until_next_version_is_selected() {
    let w = world(true);
    let screen = fixture("codex-update.txt")
        .replace("› 1. Update now", "  1. Update now")
        .replace(
            "  3. Skip until next version",
            "› 3. Skip until next version",
        );
    let r = reviewer_blocked(&w, &screen);
    w.fake.on_raw("agent-send-keys", KEYS_OK);
    let r = w.orch(&cfg()).resume_with(&r.id, true).unwrap();
    assert_eq!(r.status, Status::Blocked);
    assert!(keys_sent(&w).is_empty());
}

#[test]
fn yes_refuses_on_an_unknown_dialog() {
    let w = world(true);
    let r = builder_blocked(&w, UNKNOWN_DIALOG, true);
    w.fake.on_raw("agent-send-keys", KEYS_OK);
    let r = w.orch(&cfg()).resume_with(&r.id, true).unwrap();
    assert_eq!(r.status, Status::Blocked);
    assert!(
        r.reason.contains("not a recorded folder-trust dialog"),
        "{}",
        r.reason
    );
    assert!(keys_sent(&w).is_empty());
}

#[test]
fn yes_refuses_when_the_pane_is_not_the_tasks_worktree() {
    let w = world(true);
    let claude = fixture("agent-read-blocked.txt");
    let r = builder_blocked(&w, &claude, false); // Herdr says another folder
    w.fake.on_raw("agent-send-keys", KEYS_OK);
    let r = w.orch(&cfg()).resume_with(&r.id, true).unwrap();
    assert_eq!(r.status, Status::Blocked);
    assert!(r.reason.contains("not the task's worktree"), "{}", r.reason);
    assert!(keys_sent(&w).is_empty());
}

#[test]
fn yes_refuses_when_herdr_cannot_say_which_agent_is_in_the_pane() {
    let w = world(true);
    let claude = fixture("agent-read-blocked.txt");
    let r = builder_blocked(&w, &claude, true);
    w.fake.fail_raw(
        "agent-get",
        "{\"error\":{\"code\":\"agent_not_found\",\"message\":\"gone\"}}",
    );
    w.fake.on_raw("agent-send-keys", KEYS_OK);
    let r = w.orch(&cfg()).resume_with(&r.id, true).unwrap();
    assert_eq!(r.status, Status::Blocked);
    assert!(r.reason.contains("cannot ask Herdr"), "{}", r.reason);
    assert!(keys_sent(&w).is_empty());
}

#[test]
fn yes_refuses_when_the_task_is_not_blocked() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(r.status, Status::Done);
    w.fake.on_raw("agent-send-keys", KEYS_OK);
    let e = w.orch(&cfg()).resume_with(&r.id, true).unwrap_err();
    assert!(e.to_string().contains("is not blocked"), "{e}");
    assert!(keys_sent(&w).is_empty());
}

#[test]
fn yes_reports_a_dialog_that_is_still_on_screen_after_the_keys_and_does_not_retry() {
    let w = world(true);
    let claude = fixture("agent-read-blocked.txt");
    let r = builder_blocked(&w, &claude, true);
    w.fake.on("agent-start", "agent-start-ok.json");
    w.fake.on_raw("agent-send-keys", KEYS_OK);
    w.fake.on_raw("agent-read-visible", &claude); // the dialog never goes away
    let r = w.orch(&cfg()).resume_with(&r.id, true).unwrap();
    assert_eq!(r.status, Status::Blocked);
    assert!(r.reason.contains("still on screen"), "{}", r.reason);
    assert_eq!(keys_sent(&w), ["down", "enter"], "one attempt, no retry");
}

#[test]
fn yes_gives_the_agent_time_to_settle_before_the_task_prompt_is_sent() {
    // Live probe, 2026-11-27: Claude Code typed the task into its input but lost the Enter when the
    // prompt came right after the trust keys.
    let w = world(true);
    let claude = fixture("agent-read-blocked.txt");
    let r = builder_blocked(&w, &claude, true);
    dialog_then_ready(&w, &claude);
    let t = std::time::Instant::now();
    let r = w.orch(&cfg()).resume_with(&r.id, true).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert!(
        t.elapsed() >= std::time::Duration::from_millis(2500),
        "only {:?} between the keys and the next prompt",
        t.elapsed()
    );
}

/// A decision model that answers `p` for every question and counts its calls.
struct FakeJudge {
    p: f32,
    fail: bool,
    calls: std::cell::Cell<usize>,
}

impl FakeJudge {
    fn new(p: f32) -> Self {
        Self {
            p,
            fail: false,
            calls: std::cell::Cell::new(0),
        }
    }
}

impl Judge for FakeJudge {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn judge(&self, _task: &str) -> Result<Vec<Judgment>, JudgeError> {
        self.calls.set(self.calls.get() + 1);
        if self.fail {
            return Err(JudgeError {
                what: "the fake model broke".into(),
                fix: "fix it".into(),
            });
        }
        Ok(QUESTIONS
            .iter()
            .map(|q| Judgment {
                question: q.id,
                p_yes: self.p,
            })
            .collect())
    }
}

#[test]
fn a_model_yes_stops_a_task_the_rules_called_low_and_starts_nothing() {
    let w = world(true);
    let (c, j) = (cfg(), FakeJudge::new(0.95));
    let mut o = w.orch(&c);
    o.judge = Some(&j);
    let r = o.run(&w.repo, "add a dark mode toggle", false).unwrap();
    assert_eq!(r.status, Status::NeedsApproval);
    assert_eq!(w.count("worktree", "create"), 0, "nothing was started");
    assert_eq!(j.calls.get(), 1);
}

#[test]
fn a_model_yes_says_it_judged_the_task_risky_and_on_which_question() {
    let w = world(true);
    let (c, j) = (cfg(), FakeJudge::new(0.95));
    let mut o = w.orch(&c);
    o.judge = Some(&j);
    let r = o.run(&w.repo, "add a dark mode toggle", false).unwrap();
    assert_eq!(r.status, Status::NeedsApproval);
    for want in ["fake", "judged the task risky", "touches_auth 0.95"] {
        assert!(r.reason.contains(want), "{want} missing: {}", r.reason);
    }
    assert!(!r.reason.contains("risk is high"), "{}", r.reason);
}

#[test]
fn an_unsure_model_says_it_was_unsure_not_that_risk_is_high() {
    let w = world(true);
    let (c, j) = (cfg(), FakeJudge::new(0.5));
    let mut o = w.orch(&c);
    o.judge = Some(&j);
    let r = o.run(&w.repo, "add a dark mode toggle", false).unwrap();
    assert_eq!(r.status, Status::NeedsApproval);
    for want in ["fake", "unsure", "0.50"] {
        assert!(r.reason.contains(want), "{want} missing: {}", r.reason);
    }
    assert!(!r.reason.contains("risk is high"), "{}", r.reason);
}

#[test]
fn a_risky_word_in_the_task_is_named_as_the_reason() {
    let w = world(true);
    let c = cfg();
    let r = w
        .orch(&c)
        .run(&w.repo, "run the migration on the users table", false)
        .unwrap();
    assert_eq!(r.status, Status::NeedsApproval);
    assert!(r.reason.contains("risky word"), "{}", r.reason);
}

#[test]
fn the_model_is_asked_once_per_task_and_its_answers_are_logged_once() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let (c, j) = (cfg(), FakeJudge::new(0.05));
    let mut o = w.orch(&c);
    o.judge = Some(&j);
    let r = o.run(&w.repo, "add a dark mode toggle", false).unwrap();
    assert_eq!(r.status, Status::Done);
    assert_eq!(
        j.calls.get(),
        1,
        "the after-work decision reuses the answers"
    );
    assert_eq!(
        w.decision_lines(),
        (4 + 4) + 4 + 1,
        "four rules and four judgments at the start, four rules after the work, one outcome"
    );
    let stored = r.judged.expect("the report keeps the answers");
    assert_eq!((stored.backend.as_str(), stored.answers.len()), ("fake", 4));
}

#[test]
fn a_failed_model_call_stops_the_run_before_anything_starts() {
    let w = world(true);
    let c = cfg();
    let j = FakeJudge {
        fail: true,
        ..FakeJudge::new(0.0)
    };
    let mut o = w.orch(&c);
    o.judge = Some(&j);
    let e = o.run(&w.repo, "add a dark mode toggle", false).unwrap_err();
    assert!(e.to_string().contains("the fake model broke"), "{e}");
    assert_eq!(w.count("worktree", "create"), 0);
    assert_eq!(
        w.decision_lines(),
        0,
        "nothing was decided, so nothing is logged"
    );
}

#[test]
fn with_the_rules_backend_no_model_is_asked() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let (c, j) = (cfg(), FakeJudge::new(0.95));
    let mut o = w.orch(&c);
    o.judge = None;
    let r = o.run(&w.repo, "add a dark mode toggle", false).unwrap();
    assert_eq!(r.status, Status::Done);
    assert_eq!(j.calls.get(), 0);
    assert!(r.judged.is_none());
}

#[test]
fn an_approved_task_the_model_flagged_still_says_high_risk_after_the_work() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let (c, j) = (cfg(), FakeJudge::new(0.95));
    let mut o = w.orch(&c);
    o.judge = Some(&j);
    let r = o.run(&w.repo, "add a dark mode toggle", true).unwrap();
    assert_eq!(r.status, Status::Done);
    assert!(r.next.contains("high risk"), "{}", r.next);
    let risk = r.decisions.iter().find(|d| d.question == "risk").unwrap();
    assert_eq!(
        (risk.answer.as_str(), risk.source.as_str()),
        ("high", "rules+fake")
    );
    assert_eq!(j.calls.get(), 1);
}

// ---- a task is done only when the commit that was reviewed is the commit that was checked ----

/// A herdr that runs `side` (sh) before handing the call to the fake, when the call is
/// `herdr <first> <second> <pane glob> <text>` and the text holds `needle`.
fn herdr_with_side_effect_on(
    w: &World,
    (first, second, pane): (&str, &str, &str),
    needle: &str,
    side: &str,
) -> PathBuf {
    let p = w.fake.dir.join("herdr-side.sh");
    fs::write(
        &p,
        format!(
            "#!/bin/sh\nif [ \"$1\" = {first} ] && [ \"$2\" = {second} ]; then case \"$3\" in {pane}) case \"$4\" in *'{needle}'*) {side} ;; esac ;; esac; fi\nIGRIS_FAKE_HERDR='{}' exec sh '{}' \"$@\"\n",
            w.fake.dir.display(),
            common::SCRIPT
        ),
    )
    .unwrap();
    Command::new("chmod").arg("+x").arg(&p).status().unwrap();
    p
}

/// The same, for a prompt sent to a builder pane.
fn herdr_with_side_effect(w: &World, needle: &str, side: &str) -> PathBuf {
    herdr_with_side_effect_on(w, ("agent", "prompt", "ib-*"), needle, side)
}

fn reviewer_prompts(w: &World) -> usize {
    w.fake
        .calls()
        .iter()
        .filter(|c| c[1] == "prompt" && c[2].starts_with("ir-"))
        .count()
}

const RED: &str =
    r#"{"id":"x","result":{"matched_line":"IGRIS_EXIT_ab=1","type":"output_matched"}}"#;

#[test]
fn a_check_fix_left_uncommitted_fails_the_task_instead_of_ending_done() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    w.fake.queue_raw_ok("pane-wait-output", RED);
    let side = format!("echo fixed > '{}/a.txt'", w.wt.display());
    let mut c = cfg();
    c.policy.max_fix_rounds = 1;
    let bin = herdr_with_side_effect(&w, "The check", &side);
    let mut o = w.orch(&c);
    o.herdr.bin = bin;
    let r = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(r.status, Status::Failed, "{}", r.reason);
    assert!(r.reason.contains("uncommitted"), "{}", r.reason);
}

#[test]
fn a_review_fix_left_uncommitted_fails_the_task_instead_of_ending_done() {
    let w = world(true);
    w.fake
        .queue_raw_ok("agent-read", "@TAG@: CHANGES\nvalidate the input\n");
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let side = format!("echo validated > '{}/a.txt'", w.wt.display());
    let bin = herdr_with_side_effect(&w, "A reviewer asked for changes", &side);
    let c = cfg();
    let mut o = w.orch(&c);
    o.herdr.bin = bin;
    let r = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(r.status, Status::Failed, "{}", r.reason);
    assert!(r.reason.contains("uncommitted"), "{}", r.reason);
}

#[test]
fn a_committed_check_fix_is_reviewed_again_and_the_done_commit_is_recorded() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    w.fake.queue_raw_ok("pane-wait-output", RED);
    let wt = w.wt.display();
    let side = format!(
        "echo fixed > '{wt}/a.txt'; git -C '{wt}' -c user.name=t -c user.email=t@example.com commit -qam fix"
    );
    let bin = herdr_with_side_effect(&w, "The check", &side);
    let c = cfg();
    let mut o = w.orch(&c);
    o.herdr.bin = bin;
    let r = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(
        reviewer_prompts(&w),
        2,
        "the reviewer saw the fix before the task was done"
    );
    let head = Command::new("git")
        .args(["-C", w.wt.to_str().unwrap(), "rev-parse", "HEAD"])
        .output()
        .unwrap();
    let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
    assert_eq!(r.head_sha.as_deref(), Some(head.as_str()));
}

#[test]
fn a_commit_that_lands_while_the_reviewer_reads_is_reviewed_before_the_task_is_done() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let wt = w.wt.display();
    let side = format!(
        "echo moved > '{wt}/a.txt'; git -C '{wt}' -c user.name=t -c user.email=t@example.com commit -qam moved >/dev/null 2>&1"
    );
    let bin =
        herdr_with_side_effect_on(&w, ("agent", "prompt", "ir-*"), "Review the changes", &side);
    let c = cfg();
    let mut o = w.orch(&c);
    o.herdr.bin = bin;
    let r = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert_eq!(
        reviewer_prompts(&w),
        2,
        "the first approval was for a commit that was no longer the tip"
    );
    assert_eq!(r.reviewed_sha, r.head_sha);
}

#[test]
fn a_check_that_rewrites_a_tracked_file_does_not_pass() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let side = format!("echo changed-by-the-check > '{}/a.txt'", w.wt.display());
    let bin = herdr_with_side_effect_on(&w, ("pane", "run", "*"), "IGRIS_EXIT_", &side);
    let c = cfg();
    let mut o = w.orch(&c);
    o.herdr.bin = bin;
    let r = o.run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(r.status, Status::Failed, "{}", r.reason);
    assert!(
        r.reason.contains("the check changed tracked files"),
        "{}",
        r.reason
    );
}

// ---- risky work waits for the human's yes, before the work and before the merge ----

fn risk_of(task: &str, paths: &[&str]) -> String {
    let c = igris_core::config::Config::default();
    let paths: Vec<String> = paths.iter().map(|p| (*p).to_string()).collect();
    igris_core::decide::decide(task, &c, &paths)
        .into_iter()
        .find(|d| d.question == "risk")
        .unwrap()
        .answer
}

#[test]
fn the_default_risky_words_cover_the_common_phrasings() {
    for t in [
        "migrate the orders table",
        "add OAuth sign-in",
        "rotate the token in .env",
        "rewrite the SQL query",
        "change the login password rules",
        "truncate the sessions table",
        "update the CI release workflow",
        "store the credentials in the vault",
        "change the schema of orders",
    ] {
        assert_eq!(risk_of(t, &[]), "high", "{t}");
    }
    for t in [
        "add a dark mode toggle",
        "fix the typo in the README",
        "rename foo to count in utils.py",
        "write a unit test for the date parser",
        "speed up the user list",
        "ask the author to sign the page",
    ] {
        assert_eq!(risk_of(t, &[]), "low", "{t}");
    }
}

#[test]
fn the_default_risky_paths_cover_the_policy_file_and_ci() {
    for p in [
        "igris.toml",
        ".github/workflows/release.yml",
        "db/migrations/001.sql",
    ] {
        assert_eq!(risk_of("speed up the user list", &[p]), "high", "{p}");
    }
    assert_eq!(risk_of("speed up the user list", &["src/main.rs"]), "low");
}

#[test]
fn a_task_whose_work_touches_a_risky_path_waits_for_approval_before_merge() {
    let w = world(false);
    fs::create_dir_all(w.wt.join("db/migrations")).unwrap();
    fs::write(w.wt.join("db/migrations/001.sql"), "SELECT 1;").unwrap();
    git(&w.wt, &["add", "."]);
    git(&w.wt, &["commit", "-q", "-m", "work"]);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let c = cfg();
    let r = w
        .orch(&c)
        .run(&w.repo, "speed up the user list", false)
        .unwrap();
    assert_eq!(r.status, Status::NeedsApproval, "{}", r.reason);
    assert!(r.head_sha.is_some(), "the finished commit is recorded");
    assert!(r.reason.contains("db/migrations/001.sql"), "{}", r.reason);
    let saved = igris_core::orchestrate::load_report(&w.home, &r.id).unwrap();
    let mut value = serde_json::to_value(&saved).unwrap();
    assert_eq!(
        value["risky_paths"],
        serde_json::json!(["db/migrations/001.sql"])
    );
    let round_trip: igris_core::orchestrate::Report =
        serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(round_trip).unwrap()["risky_paths"],
        value["risky_paths"]
    );
    value.as_object_mut().unwrap().remove("risky_paths");
    let old: igris_core::orchestrate::Report = serde_json::from_value(value).unwrap();
    assert!(
        serde_json::to_value(old)
            .unwrap()
            .get("risky_paths")
            .is_none()
    );
    assert!(
        r.next.contains("igris merge") && r.next.contains("--approved"),
        "{}",
        r.next
    );
}

#[test]
fn a_task_started_with_approved_still_waits_when_the_work_touches_a_risky_path() {
    let w = world(false);
    fs::create_dir_all(w.wt.join("db/migrations")).unwrap();
    fs::write(w.wt.join("db/migrations/001.sql"), "SELECT 1;").unwrap();
    git(&w.wt, &["add", "."]);
    git(&w.wt, &["commit", "-q", "-m", "work"]);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let c = cfg();
    let r = w
        .orch(&c)
        .run(&w.repo, "speed up the user list", true)
        .unwrap();
    assert_eq!(r.status, Status::NeedsApproval, "{}", r.reason);
    assert!(r.approved, "the start approval is still on record");
    let head = Command::new("git")
        .args(["-C", w.wt.to_str().unwrap(), "rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert_eq!(
        r.head_sha.as_deref(),
        Some(String::from_utf8(head.stdout).unwrap().trim()),
        "the exact commit the yes would cover"
    );
    assert_eq!(r.risky_paths, vec!["db/migrations/001.sql".to_string()]);
    assert!(
        r.reason.contains("not these risky paths") && r.reason.contains("db/migrations/001.sql"),
        "{}",
        r.reason
    );
    assert!(r.next.contains("igris merge") && r.next.contains("--approved"));
}

#[test]
fn a_task_started_with_approved_and_a_risky_word_but_safe_paths_is_done() {
    // The yes before the work covers what the task text said; only the paths are new.
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let c = cfg();
    let r = w
        .orch(&c)
        .run(&w.repo, "run the db migration", true)
        .unwrap();
    assert_eq!(r.status, Status::Done, "{}", r.reason);
    assert!(r.risky_paths.is_empty());
}

#[test]
fn parse_verdict_reads_cannot_and_the_reason_after_it() {
    let (v, why) = parse_verdict("VERDICT-ab12: CANNOT usage limit reached\n", "VERDICT-ab12");
    assert_eq!(v.map(|v| v.as_str()), Some("cannot"));
    assert_eq!(why, "usage limit reached");
    // the instruction that offers the words must not count as an answer
    let echoed = "reply with VERDICT-ab12: and then APPROVE, CHANGES or CANNOT\n";
    assert!(parse_verdict(echoed, "VERDICT-ab12").0.is_none());
}

#[test]
fn a_reviewer_that_cannot_review_blocks_the_task_and_never_reaches_the_builder() {
    let w = world(true);
    w.fake.queue_raw_ok(
        "agent-read",
        "@TAG@: CANNOT the usage limit is reached, resets at 9:00\n",
    );
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(
        (r.status, r.stage),
        (Status::Blocked, Stage::Review),
        "{}",
        r.reason
    );
    assert_eq!(r.rounds.review, 0, "an unusable review spends no fix round");
    assert!(r.verdict.is_none(), "it is not a verdict on the code");
    assert!(r.findings.is_empty());
    assert!(
        r.reason.contains("reviewer") && r.reason.contains("usage limit is reached"),
        "{}",
        r.reason
    );
    assert!(r.next.contains("continue"), "{}", r.next);
    let builder_fix = w
        .fake
        .calls()
        .into_iter()
        .filter(|c| {
            c[1] == "prompt" && c[2].starts_with("ib-") && c[3].contains("Fix these findings")
        })
        .count();
    assert_eq!(
        builder_fix, 0,
        "the builder is never asked to fix the reviewer's problem"
    );
}

#[test]
fn continue_asks_the_reviewer_again_after_the_cause_is_fixed() {
    let w = world(true);
    w.fake
        .queue_raw_ok("agent-read", "@TAG@: CANNOT the folder does not exist\n");
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert_eq!(r.status, Status::Blocked);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = w.orch(&c).resume(&r.id).unwrap();
    assert_eq!(
        (r.status, r.verdict.as_deref()),
        (Status::Done, Some("approve")),
        "{}",
        r.reason
    );
    let reviewer_prompts = w
        .fake
        .calls()
        .iter()
        .filter(|c| c[1] == "prompt" && c[2].starts_with("ir-"))
        .count();
    assert_eq!(
        reviewer_prompts, 2,
        "one review before, one after `continue`"
    );
}

#[test]
fn the_reviewer_prompt_offers_cannot() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let c = cfg();
    w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    let asked = w
        .fake
        .calls()
        .into_iter()
        .find(|c| c[1] == "prompt" && c[2].starts_with("ir-"))
        .unwrap();
    assert!(asked[3].contains("CANNOT"), "{}", asked[3]);
}

/// The lines of a run's event file as JSON, in the order written.
fn events(w: &World, id: &str) -> Vec<serde_json::Value> {
    let path = w.home.join("runs").join(id).join("events.jsonl");
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn names(events: &[serde_json::Value]) -> Vec<&str> {
    events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect()
}

#[test]
fn a_run_writes_its_steps_in_order_and_ends_with_done() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    let ev = events(&w, &r.id);
    assert_eq!(
        names(&ev),
        [
            "decided",
            "build_started",
            "files_changed",
            "review_verdict",
            "checks_result",
            "done"
        ]
    );
    assert_eq!(ev[0]["run"], r.id.as_str());
    assert!(ev[0]["decisions"]["needs_approval"].is_string());
    assert_eq!(ev[2]["files"][0], "a.txt");
    assert_eq!(ev[3]["verdict"], "approve");
    assert_eq!(ev[4]["exit"], 0);
    assert!(ev.iter().all(|e| e["ts"].as_u64().is_some()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode(w.home.join("runs").join(&r.id).join("events.jsonl")),
            0o600
        );
        assert_eq!(mode(w.home.join("runs").join(&r.id)), 0o700);
    }
}

#[test]
fn a_failed_run_ends_with_a_failure_event_that_holds_no_screen_text() {
    let w = world(true);
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let r = w.orch(&c).run(&w.repo, "add a login page", false).unwrap();
    assert!(
        r.reason.contains("usage limit"),
        "the report keeps the screen"
    );
    let ev = events(&w, &r.id);
    let last = ev.last().unwrap();
    assert_eq!(last["event"], "failed");
    let reason = last["reason"].as_str().unwrap();
    assert!(reason.contains("no verdict"), "{reason}");
    assert!(
        !reason.contains("usage limit"),
        "screen text leaked: {reason}"
    );
}

#[test]
fn a_risky_task_that_waits_for_a_yes_says_so_in_its_events() {
    let w = world(true);
    let c = cfg();
    let r = w
        .orch(&c)
        .run(&w.repo, "rotate the auth token in the migration", false)
        .unwrap();
    assert_eq!(r.status, Status::NeedsApproval);
    let ev = events(&w, &r.id);
    assert_eq!(names(&ev), ["decided", "needs_approval"]);
    assert!(ev[1]["reason"].as_str().unwrap().contains("risky"));
}

#[test]
fn a_second_round_of_changes_is_an_event_although_the_verdict_stays() {
    let w = world(true);
    let c = cfg();
    let mut b = w
        .orch(&c)
        .run(&w.repo, "rotate the auth token in the migration", false)
        .unwrap();
    b.verdict = Some("changes".into());
    b.rounds.review = 1;
    let mut a = b.clone();
    a.rounds.review = 2;
    let v = igris_core::events::derive(Some(&b), &a);
    assert_eq!(v.len(), 1, "{v:?}");
    assert_eq!(
        (v[0].0, v[0].1["round"].clone()),
        ("review_verdict", 2.into())
    );
}

#[test]
fn an_event_after_a_failed_half_write_starts_on_its_own_line() {
    use std::io::Write;
    let w = world(true);
    let c = cfg();
    let r = w
        .orch(&c)
        .run(&w.repo, "rotate the auth token in the migration", false)
        .unwrap();
    let file = w.home.join("runs").join(&r.id).join("events.jsonl");
    fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"{\"ev")
        .unwrap();
    let mut later = r.clone();
    later.status = Status::Failed;
    igris_core::events::record(&w.home, Some(&r), &later);
    let text = fs::read_to_string(&file).unwrap();
    let last = text.lines().last().unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(last).unwrap()["event"],
        "failed",
        "{text}"
    );
}

#[test]
fn a_write_torn_inside_a_multibyte_character_hides_no_other_event() {
    use std::io::Write;
    let w = world(true);
    let c = cfg();
    let r = w
        .orch(&c)
        .run(&w.repo, "rotate the auth token in the migration", false)
        .unwrap();
    let file = w.home.join("runs").join(&r.id).join("events.jsonl");
    // The first byte of a two-byte character, then nothing: invalid UTF-8.
    fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"{\"reason\":\"caf\xC3")
        .unwrap();
    let mut later = r.clone();
    later.status = Status::Failed;
    igris_core::events::record(&w.home, Some(&r), &later);
    let text = igris_core::events::read(&w.home, &r.id).expect("the file is still readable");
    let good: Vec<String> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .map(|v| v["event"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(good, ["decided", "needs_approval", "failed"]);
}

#[test]
fn stalled_build_waits_before_reading_or_retrying() {
    let w = world(true);
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    let before = w.fake.calls().len();
    w.fake.queue_fail("agent-wait", "error-wait-timeout.txt");
    let blocked = o.resume(&first.id).unwrap();
    assert_eq!(blocked.status, Status::Blocked);
    assert_eq!(w.count("agent", "prompt"), 1);
    let calls = w.fake.calls();
    let resumed = &calls[before..];
    let wait = resumed
        .iter()
        .position(|call| call[0] == "agent" && call[1] == "wait")
        .expect("wait for the stalled builder");
    assert!(
        !resumed[..wait]
            .iter()
            .any(|call| call[0] == "agent" && call[1] == "read" && call[2].starts_with("ib-"))
    );
}

#[test]
fn stalled_build_accepts_done_with_details_but_not_an_echo_or_partial_word() {
    for (reply, expected) in [
        ("● {tag}: DONE committed abc123", 2),
        ("● {tag}:\tDONE committed abc123", 2),
        ("● {tag}:   DONE committed abc123", 2),
        ("❯ Finish with {tag}: DONE", 3),
        ("{tag}: DONEWORK", 3),
    ] {
        let w = world(true);
        w.fake
            .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
        w.fake.on_raw("agent-read", LIMIT_SCREEN);
        let c = cfg();
        let o = w.orch(&c);
        let first = o.run(&w.repo, "fix the cart", false).unwrap();
        w.fake.queue_raw_ok(
            "agent-read",
            &reply.replace("{tag}", first.build_tag.as_deref().unwrap()),
        );
        w.fake.queue_raw_ok("agent-read", APPROVE);
        assert_eq!(o.resume(&first.id).unwrap().status, Status::Done);
        assert_eq!(w.count("agent", "prompt"), expected, "{reply}");
    }
}

#[test]
fn legacy_stalled_build_resumes_after_cleaning_worktree() {
    for committed in [false, true] {
        let w = world(false);
        w.fake
            .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
        w.fake.on_raw("agent-read", LIMIT_SCREEN);
        let c = cfg();
        let o = w.orch(&c);
        let mut first = o.run(&w.repo, "fix the cart", false).unwrap();
        first.build_tag = None;
        first.build_head = None;
        igris_core::orchestrate::save_report(&w.home, &first).unwrap();
        fs::write(w.wt.join("new.txt"), "work").unwrap();
        let blocked = o.resume(&first.id).unwrap();
        assert_eq!(blocked.status, Status::Blocked);
        assert!(blocked.next.contains("commit") && blocked.next.contains("discard"));
        if committed {
            git(&w.wt, &["add", "."]);
            git(&w.wt, &["commit", "-qm", "finish"]);
        } else {
            fs::remove_file(w.wt.join("new.txt")).unwrap();
        }
        w.fake.on_raw("agent-read", APPROVE);
        let result = o.resume(&first.id).unwrap();
        assert_ne!(result.status, Status::Blocked, "{}", result.reason);
        assert_eq!(w.count("agent", "prompt"), 2);
    }
}

#[test]
fn legacy_stalled_build_blocks_once_for_a_clean_moved_head() {
    let w = world(true);
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let mut first = o.run(&w.repo, "fix the cart", false).unwrap();
    first.build_tag = None;
    first.build_head = None;
    igris_core::orchestrate::save_report(&w.home, &first).unwrap();
    assert_eq!(o.resume(&first.id).unwrap().status, Status::Blocked);
    w.fake.on_raw("agent-read", APPROVE);
    assert_eq!(o.resume(&first.id).unwrap().status, Status::Done);
    assert_eq!(w.count("agent", "prompt"), 2);
}

#[test]
fn legacy_build_retry_records_a_baseline_if_it_stalls_again() {
    let w = world(false);
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let mut first = o.run(&w.repo, "fix the cart", false).unwrap();
    first.build_tag = None;
    first.build_head = None;
    igris_core::orchestrate::save_report(&w.home, &first).unwrap();
    let retried = o.resume(&first.id).unwrap();
    assert!(retried.prompt_stalled && retried.build_head.is_some());
    let again = o.resume(&first.id).unwrap();
    assert_eq!(again.status, Status::Failed, "{}", again.reason);
    assert_eq!(w.count("agent", "prompt"), 3);
}

#[test]
fn build_baseline_is_taken_after_startup() {
    let w = world(true);
    let mut c = cfg();
    c.agents.builder = "codex".into();
    c.agents.reviewer = "claude".into();
    w.fake.on_raw("agent-read-visible", CODEX_STARTING);
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    assert_eq!(first.status, Status::Blocked);
    git(
        &w.wt,
        &["commit", "--allow-empty", "-qm", "before delivery"],
    );
    w.fake.on_raw("agent-read-visible", "› ");
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let stalled = o.resume(&first.id).unwrap();
    assert!(stalled.prompt_stalled);
    w.fake.on_raw("agent-read", APPROVE);
    let result = o.resume(&first.id).unwrap();
    assert_eq!(result.status, Status::Done, "{}", result.reason);
}

#[test]
fn clean_commit_checkpoint_survives_an_interrupted_transition() {
    let w = world(true);
    fs::write(w.wt.join("dirty.txt"), "unfinished").unwrap();
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let mut first = o.run(&w.repo, "fix the cart", false).unwrap();
    git(&w.wt, &["add", "."]);
    git(&w.wt, &["commit", "-qm", "finish"]);
    first.base = "missing-branch".into();
    igris_core::orchestrate::save_report(&w.home, &first).unwrap();
    assert!(o.resume(&first.id).is_err());
    let saved: igris_core::orchestrate::Report = serde_json::from_slice(
        &fs::read(w.home.join("tasks").join(format!("{}.json", first.id))).unwrap(),
    )
    .unwrap();
    assert_eq!(saved.stage, Stage::Build);
    assert!(saved.commit_tag.is_some());
}

#[test]
fn resumed_review_fix_rechecks_head_after_startup_wait() {
    let w = world(true);
    let mut c = cfg();
    c.agents.builder = "codex".into();
    c.agents.reviewer = "claude".into();
    w.fake.queue_raw_ok("agent-read-visible", "› ");
    w.fake.on_raw("agent-read-visible", CODEX_STARTING);
    w.fake
        .queue_raw_ok("agent-read", "@TAG@: CHANGES\nOld finding.\n");
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    assert_eq!(first.status, Status::Blocked);
    w.fake.queue_raw_ok("agent-read-visible", CODEX_STARTING);
    w.fake.on_raw("agent-read-visible", "› ");
    w.fake.on_raw("agent-read", APPROVE);
    fs::write(w.fake.dir.join("pause-visible-read"), "").unwrap();
    std::thread::scope(|s| {
        s.spawn(|| {
            while !w.fake.dir.join("visible-read-reached").exists() {
                std::thread::yield_now();
            }
            git(&w.wt, &["commit", "--allow-empty", "-qm", "during startup"]);
            fs::write(w.fake.dir.join("visible-read-release"), "").unwrap();
        });
        let result = o.resume(&first.id).unwrap();
        assert_eq!(result.status, Status::Done, "{}", result.reason);
        assert_eq!(result.rounds.review, 0);
    });
    assert_eq!(reviewer_prompts(&w), 2);
    assert!(
        !w.fake
            .calls()
            .iter()
            .filter(|call| call[1] == "prompt")
            .skip(2)
            .any(|call| call[3].contains("Old finding"))
    );
}

#[test]
fn stalled_review_fix_rechecks_changed_head_even_if_pane_read_fails() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake
        .queue_raw_ok("agent-read", "@TAG@: CHANGES\nOld finding.\n");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    git(&w.wt, &["commit", "--allow-empty", "-qm", "new head"]);
    w.fake.queue_fail("agent-read", "error-agent-missing.txt");
    w.fake.on_raw("agent-read", APPROVE);
    let result = o.resume(&first.id).unwrap();
    assert_eq!((result.status, result.rounds.review), (Status::Done, 0));
    assert_eq!(reviewer_prompts(&w), 2);
    assert_eq!(w.count("agent", "prompt"), 4);
}

#[test]
fn stalled_check_fix_reruns_checks_before_retrying() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.queue_raw_ok("agent-read", APPROVE);
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    w.fake.queue_raw_ok("pane-wait-output", RED);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    let result = o.resume(&first.id).unwrap();
    assert_eq!((result.status, result.rounds.fix), (Status::Done, 0));
    assert_eq!(w.count("pane", "run"), 2);
    assert_eq!(w.count("agent", "prompt"), 3);
}

#[test]
fn stalled_commit_reminder_waits_and_does_not_resend_the_build() {
    let w = world(true);
    fs::write(w.wt.join("dirty.txt"), "unfinished").unwrap();
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    w.fake.queue_fail("agent-wait", "error-wait-timeout.txt");
    assert_eq!(o.resume(&first.id).unwrap().status, Status::Blocked);
    assert_eq!(w.count("agent", "prompt"), 2);
    git(&w.wt, &["add", "."]);
    git(&w.wt, &["commit", "-qm", "finish"]);
    w.fake.on_raw("agent-read", APPROVE);
    assert_eq!(o.resume(&first.id).unwrap().status, Status::Done);
    assert_eq!(w.count("agent", "prompt"), 3);
}

#[test]
fn stalled_fix_accepts_done_with_details() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake
        .queue_raw_ok("agent-read", "@TAG@: CHANGES\nFinding.\n");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    w.fake.queue_raw_ok(
        "agent-read",
        &format!(
            "● {}: DONE committed abc123",
            first.fix_tag.as_deref().unwrap()
        ),
    );
    w.fake.on_raw("agent-read", APPROVE);
    assert_eq!(o.resume(&first.id).unwrap().status, Status::Done);
    assert_eq!(w.count("agent", "prompt"), 4);
}

#[test]
fn stalled_review_fix_with_dirty_worktree_repeats_review() {
    let w = world(true);
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    w.fake
        .queue_raw_ok("agent-read", "@TAG@: CHANGES\nOld finding.\n");
    w.fake.on_raw("agent-read", LIMIT_SCREEN);
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    fs::write(w.wt.join("dirty.txt"), "unfinished").unwrap();
    w.fake.on_raw("agent-read", APPROVE);
    let result = o.resume(&first.id).unwrap();
    assert_eq!(result.status, Status::Failed);
    assert_eq!(result.rounds.review, 0);
    let calls = w.fake.calls();
    assert!(
        !calls
            .iter()
            .filter(|call| call[1] == "prompt")
            .skip(3)
            .any(|call| call[3].contains("Old finding"))
    );
}

#[test]
fn stalled_build_does_not_retry_after_the_worktree_changes() {
    for dirty in [false, true] {
        let w = world(true);
        w.fake
            .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
        w.fake.on_raw("agent-read", LIMIT_SCREEN);
        let c = cfg();
        let o = w.orch(&c);
        let first = o.run(&w.repo, "fix the cart", false).unwrap();
        if dirty {
            fs::write(w.wt.join("unfinished.txt"), "unfinished").unwrap();
        } else {
            git(&w.wt, &["commit", "--allow-empty", "-qm", "new head"]);
        }
        let result = o.resume(&first.id).unwrap();
        assert_eq!(result.status, Status::Blocked);
        assert_eq!(w.count("agent", "prompt"), 1);
    }
}

#[test]
fn legacy_stalled_build_rechecks_worktree_after_startup_wait() {
    for committed in [false, true] {
        let w = world(false);
        let mut c = cfg();
        c.agents.builder = "codex".into();
        w.fake
            .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
        let o = w.orch(&c);
        let mut first = o.run(&w.repo, "fix the cart", false).unwrap();
        first.build_tag = None;
        first.build_head = None;
        igris_core::orchestrate::save_report(&w.home, &first).unwrap();
        w.fake.queue_raw_ok("agent-read-visible", CODEX_STARTING);
        w.fake.on_raw("agent-read-visible", "› ");
        fs::write(w.fake.dir.join("pause-visible-read"), "").unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                while !w.fake.dir.join("visible-read-reached").exists() {
                    std::thread::yield_now();
                }
                fs::write(w.wt.join("during-startup.txt"), "work").unwrap();
                if committed {
                    git(&w.wt, &["add", "."]);
                    git(&w.wt, &["commit", "-qm", "during startup"]);
                }
                fs::write(w.fake.dir.join("visible-read-release"), "").unwrap();
            });
            let result = o.resume(&first.id).unwrap();
            assert_eq!(
                w.count("agent", "prompt"),
                1,
                "prompt sent after worktree changed"
            );
            assert_eq!(result.status, Status::Blocked);
        });
    }
}

#[test]
fn legacy_retry_checks_worktree_after_second_startup_wait() {
    let w = world(false);
    let mut c = cfg();
    c.agents.builder = "codex".into();
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    let o = w.orch(&c);
    let mut first = o.run(&w.repo, "fix the cart", false).unwrap();
    first.build_tag = None;
    first.build_head = None;
    igris_core::orchestrate::save_report(&w.home, &first).unwrap();
    // Hold the first failed read in its error fixture until the pause is armed.
    // The fake checks for the pause before opening this FIFO.
    w.fake
        .queue_fail("agent-read-visible", "error-agent-missing.txt");
    let first_read = fs::read_dir(w.fake.dir.join("queue"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("agent-read-visible.")
        })
        .unwrap();
    let error = fs::read(&first_read).unwrap();
    fs::remove_file(&first_read).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&first_read)
            .status()
            .unwrap()
            .success()
    );
    w.fake.queue_raw_ok("agent-read-visible", CODEX_STARTING);
    w.fake.on_raw("agent-read-visible", "› ");
    std::thread::scope(|s| {
        s.spawn(|| {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;

            let result = (|| -> Result<(), String> {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                let mut first = loop {
                    match fs::OpenOptions::new()
                        .write(true)
                        .custom_flags(libc::O_NONBLOCK)
                        .open(&first_read)
                    {
                        Ok(file) => break file,
                        Err(e) if e.raw_os_error() == Some(libc::ENXIO) => {
                            if std::time::Instant::now() >= deadline {
                                // Unblock a reader that arrives as the deadline expires,
                                // and make later readers see an ordinary error fixture.
                                let guard = fs::OpenOptions::new()
                                    .read(true)
                                    .write(true)
                                    .custom_flags(libc::O_NONBLOCK)
                                    .open(&first_read)
                                    .map_err(|e| e.to_string())?;
                                fs::remove_file(&first_read).map_err(|e| e.to_string())?;
                                fs::write(&first_read, &error).map_err(|e| e.to_string())?;
                                drop(guard);
                                return Err("first visible read not reached".into());
                            }
                            std::thread::yield_now();
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                };
                fs::write(w.fake.dir.join("pause-visible-read"), "").map_err(|e| e.to_string())?;
                first.write_all(&error).map_err(|e| e.to_string())?;
                drop(first);
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !w.fake.dir.join("visible-read-reached").exists() {
                    if std::time::Instant::now() >= deadline {
                        return Err("second visible read not reached".into());
                    }
                    std::thread::yield_now();
                }
                fs::write(w.wt.join("during-second-startup.txt"), "work")
                    .map_err(|e| e.to_string())?;
                Ok(())
            })();
            // Also release the fake on failure so the test cannot hang.
            fs::write(w.fake.dir.join("visible-read-release"), "").unwrap();
            result.unwrap();
        });
        let result = o.resume(&first.id).unwrap();
        assert_eq!(result.status, Status::Blocked);
        assert_eq!(w.count("agent", "prompt"), 1);
    });
}

#[test]
fn legacy_startup_block_preserves_baseline_when_base_moves() {
    let w = world(false);
    let mut c = cfg();
    c.agents.builder = "codex".into();
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    let o = w.orch(&c);
    let mut first = o.run(&w.repo, "fix the cart", false).unwrap();
    first.build_tag = None;
    first.build_head = None;
    igris_core::orchestrate::save_report(&w.home, &first).unwrap();
    w.fake.on_raw("agent-read-visible", CODEX_STARTING);
    let blocked = o.resume(&first.id).unwrap();
    assert_eq!(blocked.status, Status::Blocked);
    git(&w.repo, &["commit", "--allow-empty", "-qm", "base moved"]);
    w.fake.on_raw("agent-read-visible", "› ");
    let retried = o.resume(&first.id).unwrap();
    assert_eq!(w.count("agent", "prompt"), 2, "{}", retried.reason);

    // A later clean builder commit remains valid evidence of completed legacy work.
    let mut legacy = blocked;
    legacy.build_tag = None;
    igris_core::orchestrate::save_report(&w.home, &legacy).unwrap();
    fs::write(w.wt.join("builder.txt"), "work").unwrap();
    git(&w.wt, &["add", "."]);
    git(&w.wt, &["commit", "-qm", "builder work"]);
    w.fake.on_raw("agent-read", APPROVE);
    let completed = o.resume(&first.id).unwrap();
    assert_eq!(completed.status, Status::Done, "{}", completed.reason);
    assert_eq!(w.count("agent", "prompt"), 3); // initial, retry, review
}

#[test]
fn legacy_retry_survives_repeated_codex_startup() {
    let w = world(false);
    let mut c = cfg();
    c.agents.builder = "codex".into();
    w.fake.on_raw("agent-read-visible", "› ");
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    let o = w.orch(&c);
    let mut first = o.run(&w.repo, "fix the cart", false).unwrap();
    first.build_tag = None;
    first.build_head = None;
    igris_core::orchestrate::save_report(&w.home, &first).unwrap();
    w.fake.on_raw("agent-read-visible", CODEX_STARTING);
    let blocked = o.resume(&first.id).unwrap();
    assert_eq!(blocked.status, Status::Blocked);
    w.fake.on_raw("agent-read-visible", "› ");
    let result = o.resume(&first.id).unwrap();
    assert_ne!(result.status, Status::Blocked, "{}", result.reason);
    assert_eq!(w.count("agent", "prompt"), 2);
}

#[test]
fn legacy_recovery_compares_against_saved_baseline_when_base_moves() {
    let w = world(false);
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    let c = cfg();
    let o = w.orch(&c);
    let mut first = o.run(&w.repo, "fix the cart", false).unwrap();
    first.build_tag = None;
    first.build_head = None;
    igris_core::orchestrate::save_report(&w.home, &first).unwrap();
    fs::write(w.wt.join("dirty.txt"), "work").unwrap();
    assert_eq!(o.resume(&first.id).unwrap().status, Status::Blocked);
    fs::remove_file(w.wt.join("dirty.txt")).unwrap();
    git(&w.repo, &["commit", "--allow-empty", "-qm", "base moved"]);
    let result = o.resume(&first.id).unwrap();
    assert_eq!(w.count("agent", "prompt"), 2, "{}", result.reason);
}

#[test]
fn accepted_late_build_is_saved_before_diff_failure() {
    let w = world(true);
    w.fake
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    let c = cfg();
    let o = w.orch(&c);
    let mut first = o.run(&w.repo, "fix the cart", false).unwrap();
    w.fake.on_raw(
        "agent-read",
        &format!("{}: DONE", first.build_tag.as_deref().unwrap()),
    );
    first.base = "missing-branch".into();
    igris_core::orchestrate::save_report(&w.home, &first).unwrap();
    assert!(o.resume(&first.id).is_err());
    let saved: igris_core::orchestrate::Report = serde_json::from_slice(
        &fs::read(w.home.join("tasks").join(format!("{}.json", first.id))).unwrap(),
    )
    .unwrap();
    assert!(saved.commit_tag.is_some());
    assert!(!saved.prompt_stalled);
}

#[test]
fn late_commit_done_with_dirty_files_fails_without_another_reminder() {
    let w = world(true);
    fs::write(w.wt.join("dirty.txt"), "unfinished").unwrap();
    w.fake
        .queue_ok("agent-prompt", "agent-prompt-ok.json")
        .queue_fail("agent-prompt", "error-agent-prompt-stalled.txt");
    let c = cfg();
    let o = w.orch(&c);
    let first = o.run(&w.repo, "fix the cart", false).unwrap();
    w.fake.on_raw(
        "agent-read",
        &format!("{}: DONE", first.commit_tag.as_deref().unwrap()),
    );
    let result = o.resume(&first.id).unwrap();
    assert_eq!(result.status, Status::Failed);
    assert_eq!(w.count("agent", "prompt"), 2);
}

#[test]
fn load_report_rejects_fifo_without_blocking() {
    let home = tmp("report-fifo");
    fs::create_dir_all(home.join("tasks")).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(home.join("tasks/task.json"))
            .status()
            .unwrap()
            .success()
    );
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = igris_core::orchestrate::load_report(&home, "task");
        let _ = tx.send(matches!(
            result,
            Err(igris_core::orchestrate::OrchError::NoTask(_))
        ));
    });
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(2)), Ok(true));
}

/// A report written before approval records existed loads with none, and a report with none is saved
/// without the field: the file an old IGris wrote and the file this one writes are the same.
#[test]
fn a_report_without_approval_records_loads_and_is_saved_without_them() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    // A report with no records, as an older IGris wrote it: no `approvals` key.
    let path = w.home.join("tasks").join(format!("{}.json", r.id));
    let mut v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("approvals");
    fs::write(&path, v.to_string()).unwrap();
    let loaded = igris_core::orchestrate::load_report(&w.home, &r.id).unwrap();
    assert!(loaded.approvals.is_empty());
    igris_core::orchestrate::save_report(&w.home, &loaded).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("approvals"), "{text}");
    let again = igris_core::orchestrate::load_report(&w.home, &r.id).unwrap();
    igris_core::orchestrate::save_report(&w.home, &again).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

// ---- M2 slice 3: a start leaves a record of what was approved to start ----

fn start_records(r: &igris_core::orchestrate::Report) -> Vec<serde_json::Value> {
    serde_json::to_value(&r.approvals)
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn an_approved_start_records_the_method_the_digest_and_that_the_task_started() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let c = cfg();
    let r = w
        .orch(&c)
        .run(&w.repo, "run the db migration", true)
        .unwrap();
    let recs = start_records(&r);
    assert_eq!(recs.len(), 3, "{recs:?}");
    let a = &recs[0];
    assert_eq!(
        (a["entry"].as_str(), a["kind"].as_str()),
        (Some("approval"), Some("start"))
    );
    assert_eq!(
        (a["method"].as_str(), a["binding"].as_str()),
        (Some("flag"), Some("checked"))
    );
    assert_eq!(a["task"], r.id.as_str());
    assert!(
        a.get("ref").is_none() && a.get("commit").is_none(),
        "a start names no commit"
    );
    assert_eq!(
        a["subject"],
        igris_core::approval::start_subject(
            "run the db migration",
            &igris_core::orchestrate::start_policy(&c)
        )
        .as_str()
    );
    assert_eq!(
        a["expires_at"].as_u64().unwrap() - a["issued_at"].as_u64().unwrap(),
        86_400
    );
    assert_eq!(
        (recs[1]["phase"].as_str(), recs[2]["phase"].as_str()),
        (Some("claimed"), Some("succeeded"))
    );
    assert!(r.approved, "the boolean stays for older readers");
}

#[test]
fn home_says_so_when_its_start_box_was_answered() {
    use igris_core::approval::Method;
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = w
        .orch(&cfg())
        .run_start(
            &w.repo,
            "run the db migration",
            Some(Method::HomeConfirmation),
            None,
        )
        .unwrap();
    assert_eq!(start_records(&r)[0]["method"], "home_confirmation");
}

#[test]
fn a_task_that_needed_no_approval_records_none_required() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    let recs = start_records(&r);
    assert_eq!(recs[0]["method"], "none_required");
    assert_eq!(recs[0]["kind"], "start");
    assert!(!r.approved);
}

#[test]
fn a_task_held_before_start_records_no_approval() {
    let w = world(true);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "run the db migration", false)
        .unwrap();
    assert_eq!(r.status, Status::NeedsApproval);
    assert!(
        r.approvals.is_empty(),
        "nobody approved anything: {:?}",
        r.approvals
    );
}

#[test]
fn the_start_digest_covers_the_task_text_and_the_policy_that_held_it() {
    let subject = |task: &str, tweak: &dyn Fn(&mut igris_core::config::Config)| {
        let w = world(true);
        w.fake.queue_raw_ok("agent-read", APPROVE);
        let mut c = cfg();
        tweak(&mut c);
        let r = w.orch(&c).run(&w.repo, task, true).unwrap();
        start_records(&r)[0]["subject"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let base = subject("run the db migration", &|_| {});
    assert_eq!(
        base,
        subject("run the db migration", &|_| {}),
        "the same start gives the same digest"
    );
    assert_ne!(base, subject("run the db migration now", &|_| {}));
    assert_ne!(
        base,
        subject("run the db migration", &|c| c.checks.command =
            "echo checked".into())
    );
    assert_ne!(
        base,
        subject("run the db migration", &|c| c
            .policy
            .risky_words
            .push("deploy".into()))
    );
    assert_ne!(
        base,
        subject("run the db migration", &|c| c.agents.builder =
            "codex".into())
    );
}

#[test]
fn only_a_yes_that_was_given_can_start_a_task_and_a_signed_one_is_not_accepted_yet() {
    use igris_core::approval::Method;
    for method in [Method::NoneRequired, Method::Signed, Method::LegacyUnknown] {
        let w = world(true);
        let err = w
            .orch(&cfg())
            .run_start(&w.repo, "run the db migration", Some(method), None)
            .unwrap_err();
        assert!(matches!(err, OrchError::Invalid(_)), "{method:?}: {err}");
        assert!(w.fake.calls().is_empty(), "{method:?}: nothing started");
        assert!(
            igris_core::orchestrate::list_reports(&w.home)
                .unwrap()
                .is_empty(),
            "{method:?}"
        );
    }
}

#[test]
fn the_start_digest_leaves_out_agent_arguments() {
    let subject = |args: &[&str]| {
        let w = world(true);
        w.fake.queue_raw_ok("agent-read", APPROVE);
        let mut c = cfg();
        c.agents.builder_args = args.iter().map(|s| s.to_string()).collect();
        let r = w
            .orch(&c)
            .run(&w.repo, "run the db migration", true)
            .unwrap();
        start_records(&r)[0]["subject"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        subject(&[]),
        subject(&["--api-key=sk-secret"]),
        "arguments may hold a secret"
    );
}

#[test]
fn a_task_remembers_the_tip_of_the_base_it_started_from() {
    let w = world(true);
    w.fake.queue_raw_ok("agent-read", APPROVE);
    let tip = igris_core::git::run(&w.repo, &["rev-parse", "refs/heads/main"])
        .unwrap()
        .trim()
        .to_string();
    let r = w
        .orch(&cfg())
        .run(&w.repo, "add a login page", false)
        .unwrap();
    assert_eq!(r.base_sha.as_deref(), Some(tip.as_str()));
    // A task held before start has not started: it has no base to remember.
    let w = world(true);
    let r = w
        .orch(&cfg())
        .run(&w.repo, "run the db migration", false)
        .unwrap();
    assert_eq!(r.base_sha, None);
}
