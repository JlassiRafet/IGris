mod common;

use common::*;

const PERMISSION: &str = r#"{"event": {"type": "permission", "id": "p1", "kind": "edit", "command": null, "paths": ["notes.txt"], "cwd": ".", "network_hosts": [], "raw": {}}}
{"write": {"path": "notes.txt", "content": "approved\n"}}
"#;

const EDIT: &str = r#"{"write": {"path": "out.txt", "content": "done\n"}}
"#;

fn check(out: &std::process::Output, code: i32) -> String {
    let stdout = text(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(code),
        "stdout:\n{stdout}\nstderr:\n{}",
        text(&out.stderr)
    );
    stdout
}

#[test]
fn a_typed_answer_lets_the_agent_go_on() {
    for (answer, said) in [("once", "allowed once"), ("task", "allowed for this task")] {
        let e = env(PERMISSION);
        let stdout = check(&e.run_with("note please", &format!("{answer}\nkeep\n")), 0);
        assert!(stdout.contains("wants to edit files:"), "{stdout}");
        assert!(stdout.contains("  path     notes.txt"), "{stdout}");
        assert!(stdout.contains(&format!("Answered: {said}.")), "{stdout}");
        let (_, commit) = ready_line(&stdout);
        assert_eq!(
            git(&e.repo, &["show", &format!("{commit}:notes.txt")]),
            "approved"
        );
        assert_eq!(e.state(&stdout), "ready");
    }
}

#[test]
fn an_empty_line_or_another_word_asks_again_and_answers_nothing() {
    let e = env(PERMISSION);
    let stdout = check(&e.run_with("note please", "\nyes\ny\nonce\nkeep\n"), 0);
    assert_eq!(
        stdout.matches("Type once, task, deny, cancel").count(),
        4,
        "{stdout}"
    );
    assert!(stdout.contains("Nothing was typed, and there is no default."));
    assert!(stdout.contains("\"yes\" isn't one of the answers."));
    assert!(stdout.contains("Answered: allowed once."));
}

#[test]
fn deny_skips_the_action_and_cancel_stops_the_task() {
    let e = env(PERMISSION);
    let stdout = check(&e.run_with("note please", "deny\n"), 0);
    assert!(stdout.contains("Answered: denied."), "{stdout}");
    assert!(
        stdout.contains("Ready: branch ") && stdout.contains("; no commit."),
        "{stdout}"
    );
    assert!(stdout.contains("No land card:"), "{stdout}");

    let e = env(PERMISSION);
    let stdout = check(&e.run_with("note please", "cancel\n"), 130);
    assert!(
        stdout.contains("Answered: denied; the task stops."),
        "{stdout}"
    );
    assert!(stdout.trim_end().ends_with("! interrupted"), "{stdout}");
    assert_eq!(e.state(&stdout), "stopped");
}

#[test]
fn closed_input_never_answers() {
    // At a permission card: no answer, the task stops.
    let e = env(PERMISSION);
    let stdout = check(&e.run_with("note please", ""), 130);
    assert!(
        stdout.contains("input is closed, and the card stays unanswered"),
        "{stdout}"
    );
    assert!(!stdout.contains("Answered"), "{stdout}");
    // The stop is asynchronous; wait for it.
    let mut state = e.state(&stdout);
    for _ in 0..100 {
        if state != "needs_you" && state != "running" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        state = e.state(&stdout);
    }
    assert_eq!(state, "stopped");

    // At the land card: nothing lands, the task stays Ready.
    let e = env(EDIT);
    let stdout = check(&e.run_with("edit", ""), 0);
    assert!(stdout.contains("stays Ready; nothing landed."), "{stdout}");
    assert_eq!(e.state(&stdout), "ready");
    assert_eq!(git(&e.repo, &["rev-parse", "main"]), e.base);
}

/// The line after `label` on the card, split into the short id and the subject.
fn entry(stdout: &str, label: &str) -> (String, String) {
    let mut lines = stdout.lines();
    lines
        .find(|l| *l == label)
        .unwrap_or_else(|| panic!("no {label:?} in:\n{stdout}"));
    let l = lines.next().unwrap().strip_prefix("    ").unwrap();
    let (short, subject) = l.split_once("  ").unwrap();
    (short.to_owned(), subject.to_owned())
}

#[test]
fn the_land_card_shows_short_ids_subjects_size_and_how_to_see_the_diff() {
    let e = env(EDIT);
    let stdout = check(&e.run_with("edit", "land\n"), 0);
    let (branch, _) = ready_line(&stdout);
    let (merge, merge_subject) = entry(&stdout, "  Proposed merge, not landed yet");
    let (task, task_subject) = entry(&stdout, &format!("  Task commit, branch {branch}"));
    let (target, target_subject) = entry(&stdout, "  Target commit, branch main (current)");
    assert_eq!(merge_subject, format!("Merge {branch} into main"));
    assert_eq!(task_subject, "igris: edit");
    assert_eq!(target_subject, "init");
    let full = |short: &str| {
        git(
            &e.repo,
            &["rev-parse", "--verify", &format!("{short}^{{commit}}")],
        )
    };
    let merge_full = full(&merge);
    // git's own abbreviation, and no full ids anywhere on the card.
    for short in [&merge, &task, &target] {
        assert_eq!(
            *short,
            git(&e.repo, &["rev-parse", "--short", &full(short)])
        );
    }
    assert_eq!(full(&target), e.base);
    assert!(
        !stdout.contains(&e.base) && !stdout.contains(&merge_full),
        "{stdout}"
    );
    assert!(
        stdout.contains("  Changes: 1 file changed, 1 insertion(+), 0 deletions(-)\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "  See exactly what lands in main: git diff {target} {merge}\n"
        )),
        "{stdout}"
    );
    assert_eq!(
        git(&e.repo, &["diff", "--name-only", &target, &merge]),
        "out.txt"
    );
    assert!(
        stdout.contains(&format!("Landed: main is now at {merge}.")),
        "{stdout}"
    );
    assert_eq!(git(&e.repo, &["rev-parse", "main"]), merge_full);
    assert_eq!(e.state(&stdout), "landed");
    assert!(e.repo.join("out.txt").exists());
}

#[test]
fn details_show_people_dates_parents_and_messages_as_recorded() {
    let e = env(EDIT);
    let stdout = check(&e.run_with("edit", "details\nkeep\n"), 0);
    let (_, task) = ready_line(&stdout);
    let task = git(&e.repo, &["rev-parse", &task]);
    assert!(
        stdout.contains(
            "Author and committer are what git recorded; they don't prove who did the work."
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("    commit     {task}\n")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("    parents    {}\n", e.base)),
        "{stdout}"
    );
    assert!(
        stdout.contains("    author     Test <test@example.invalid>, "),
        "{stdout}"
    );
    assert!(stdout.contains("      igris: edit\n"), "{stdout}");
    // Details answer nothing: the prompt comes back.
    assert_eq!(
        stdout.matches("Type land, keep, drop, details").count(),
        2,
        "{stdout}"
    );
    assert!(stdout.contains("Kept: task "), "{stdout}");
}

#[test]
fn keep_and_drop_land_nothing() {
    let e = env(EDIT);
    let stdout = check(&e.run_with("edit", "keep\n"), 0);
    assert!(stdout.contains("Kept: task "), "{stdout}");
    assert_eq!(e.state(&stdout), "ready");

    let e = env(EDIT);
    let stdout = check(&e.run_with("edit", "drop\n"), 0);
    assert!(stdout.contains("Dropped task "), "{stdout}");
    assert_eq!(e.state(&stdout), "dropped");
    assert_eq!(git(&e.repo, &["rev-parse", "main"]), e.base);
}

#[test]
fn a_refused_land_says_why_and_asks_again() {
    let rec = r#"{"write": {"path": ".github/workflows/ci.yml", "content": "on: push\n"}}
"#;
    let e = env(rec);
    let out = e.run_with("ci", "land\nkeep\n");
    let stdout = check(&out, 0);
    let err = text(&out.stderr);
    assert!(
        stdout.contains("  Flag: automation changed: .github/workflows/ci.yml"),
        "{stdout}"
    );
    assert!(err.contains("changes files that run code"), "{err}");
    assert!(stdout.contains("Kept: task "), "{stdout}");
    assert_eq!(git(&e.repo, &["rev-parse", "main"]), e.base);
}

#[test]
fn agent_text_on_a_card_is_shown_but_never_acts_on_the_terminal() {
    let rec = r#"{"event": {"type": "permission", "id": "p1", "kind": "execute", "command": "echo \u001b[31mred\u001b]0;title\u0007 \u202egnp.exe", "paths": [], "cwd": ".", "network_hosts": ["evil\u001b[2J.example"], "raw": {"x": "\u009b31m"}}}
"#;
    let e = env(rec);
    let out = e.run_with("escape", "once\nkeep\n");
    let stdout = check(&out, 0);
    for bad in ['\x1b', '\x07', '\u{202e}', '\u{9b}'] {
        assert!(
            !stdout.contains(bad),
            "{bad:?} reached the terminal:\n{stdout}"
        );
    }
    assert!(
        stdout.contains("  command  echo \\u{1b}[31mred\\u{1b}]0;title\\u{7} \\u{202e}gnp.exe"),
        "{stdout}"
    );
    assert!(
        stdout.contains("  network  evil\\u{1b}[2J.example"),
        "{stdout}"
    );
}

#[test]
fn commit_subjects_on_the_land_card_are_cleaned_and_capped() {
    let e = env(EDIT);
    let long = "x".repeat(200);
    git(
        &e.repo,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            &format!("\x1b[2Jmain \u{202e}evil {long}"),
        ],
    );
    let out = e.run_with("edit \x1b]0;title\x07 now", "details\nkeep\n");
    let stdout = check(&out, 0);
    for bad in ['\x1b', '\x07', '\u{202e}'] {
        assert!(
            !stdout.contains(bad),
            "{bad:?} reached the terminal:\n{stdout}"
        );
    }
    let (_, target) = entry(&stdout, "  Target commit, branch main (current)");
    assert!(
        target.starts_with("\\u{1b}[2Jmain \\u{202e}evil xxx"),
        "{target}"
    );
    assert!(
        target.ends_with('…') && target.chars().count() <= 65,
        "{target}"
    );
    let (_, task) = entry(
        &stdout,
        &format!("  Task commit, branch {}", ready_line(&stdout).0),
    );
    assert!(task.contains("\\u{1b}]0;title\\u{7}"), "{task}");
    // The details view prints the whole message, cleaned.
    assert!(stdout.contains(&long), "{stdout}");
}
