#![cfg(unix)] // the fake `curl` is a shell script
//! The Jev adapter: a fixed `curl`, the key on stdin only, the task text in a private file.
use igris_core::jev::{JevJudge, MODEL, URL};
use igris_core::judge::{Judge, QUESTIONS};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const KEY: &str = "tsk_live_SECRET123";

fn tmp(name: &str) -> PathBuf {
    igris_core::testdir::make(&format!("jev-{name}"))
}

const BODY: &str = r#"{"model":"jev-1.14.0","answers":{"touches_auth":{"type":"noul","noul":0.62},"handles_secrets":{"type":"noul","noul":0.05},"changes_data":{"type":"noul","noul":0.93},"changes_release":{"type":"noul","noul":0.30}},"usage":{"input_tokens":1,"output_tokens":1}}"#;

/// A fake `curl` that records argv, stdin, the file named by `@file` and its path, then prints
/// `reply` followed by a newline and the status code (what `--write-out` asks curl to add).
fn fake(d: &Path, reply: &str, status: u16, tail: &str) -> PathBuf {
    let p = d.join("curl");
    let dir = d.display();
    fs::write(
        &p,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{dir}/args'\ncat > '{dir}/stdin'\nfor a in \"$@\"; do case \"$a\" in @*) cp \"${{a#@}}\" '{dir}/body'; printf '%s' \"${{a#@}}\" > '{dir}/bodypath';; esac; done\n{tail}\nprintf '%s\\n%s' '{reply}' {status}\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn judge(d: &Path, reply: &str, status: u16) -> JevJudge {
    let mut j = JevJudge::with_key(Some(KEY.into())).unwrap();
    j.curl = fake(d, reply, status, "");
    j.timeout = Duration::from_secs(20);
    j
}

fn read(d: &Path, f: &str) -> String {
    fs::read_to_string(d.join(f)).unwrap()
}

#[test]
fn the_command_is_fixed_and_neither_the_key_nor_the_task_is_in_the_argv() {
    let d = tmp("argv");
    let task = "Rotate the key; rm -rf / && echo \"quoted\"";
    judge(&d, BODY, 200).judge(task).unwrap();
    let args = read(&d, "args");
    let a: Vec<&str> = args.lines().collect();
    for want in [
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--max-time",
    ] {
        assert!(a.contains(&want), "{want} in {a:?}");
    }
    assert!(a.windows(2).any(|w| w == ["--config", "-"]), "{a:?}");
    assert!(a.windows(2).any(|w| w == ["--url", URL]), "{a:?}");
    assert!(!args.contains(KEY), "the key is not in the argv");
    assert!(!args.contains("rm -rf"), "the task is not in the argv");
}

#[test]
fn the_key_reaches_curl_only_on_stdin_as_a_bearer_header() {
    let d = tmp("stdin");
    judge(&d, BODY, 200).judge("add a toggle").unwrap();
    assert_eq!(
        read(&d, "stdin"),
        format!("header = \"Authorization: Bearer {KEY}\"\n")
    );
    assert!(
        !read(&d, "body").contains(KEY),
        "the key is not in the request body file"
    );
}

#[test]
fn the_body_holds_the_pinned_model_the_task_and_the_four_noul_questions() {
    let d = tmp("body");
    judge(&d, BODY, 200).judge("line one\nline two").unwrap();
    let v: serde_json::Value = serde_json::from_str(&read(&d, "body")).unwrap();
    assert_eq!(v["model"], MODEL);
    assert!(
        MODEL.starts_with("jev-1."),
        "a versioned id, not a floating alias: {MODEL}"
    );
    assert_eq!(v["state"], "line one line two");
    for q in &QUESTIONS {
        assert_eq!(v["questions"][q.id]["type"], "noul", "{}", q.id);
        assert_eq!(v["questions"][q.id]["instructions"], q.instruction);
    }
}

#[test]
fn the_answers_come_back_in_question_order() {
    let d = tmp("answers");
    let got = judge(&d, BODY, 200).judge("x").unwrap();
    let got: Vec<_> = got.iter().map(|j| (j.question, j.p_yes)).collect();
    assert_eq!(
        got,
        [
            ("touches_auth", 0.62),
            ("handles_secrets", 0.05),
            ("changes_data", 0.93),
            ("changes_release", 0.30)
        ]
    );
}

#[test]
fn the_request_file_is_gone_after_success_and_after_failure() {
    let d = tmp("gone");
    judge(&d, BODY, 200).judge("x").unwrap();
    assert!(
        !PathBuf::from(read(&d, "bodypath")).exists(),
        "after success"
    );
    let d = tmp("gone2");
    judge(&d, "{}", 500).judge("x").unwrap_err();
    assert!(
        !PathBuf::from(read(&d, "bodypath")).exists(),
        "after failure"
    );
}

#[test]
fn no_error_message_carries_the_key() {
    for (status, tail) in [
        (401, ""),
        (429, ""),
        (500, ""),
        (400, ""),
        (422, ""),
        // curl itself fails and says the header it was given.
        (200, "exit 6"),
    ] {
        let d = tmp("leak");
        // A server or a proxy that echoes the Authorization header back.
        let mut j = JevJudge::with_key(Some(KEY.into())).unwrap();
        j.curl = fake(
            &d,
            &format!("{{\"detail\":\"you sent {KEY}\"}}"),
            status,
            &format!("echo 'curl: sent {KEY}' >&2; {tail}"),
        );
        j.timeout = Duration::from_secs(20);
        let e = j.judge("x").unwrap_err();
        assert!(!format!("{e} {e:?}").contains(KEY), "{status}: {e}");
    }
    assert!(!format!("{:?}", JevJudge::with_key(Some(KEY.into())).unwrap()).contains(KEY));
}

#[test]
fn http_statuses_become_plain_errors_with_a_fix() {
    let cases = [
        (401, "{}", "refused the key"),
        (429, "{}", "rate limit"),
        (400, "{\"detail\":\"state is empty\"}", "state is empty"),
        (
            422,
            "{\"detail\":[{\"msg\":\"field required\"}]}",
            "field required",
        ),
        (500, "{}", "500"),
    ];
    for (status, reply, want) in cases {
        let d = tmp("status");
        let e = judge(&d, reply, status).judge("x").unwrap_err();
        assert!(e.what.contains(want), "{status}: {e}");
        assert!(!e.fix.is_empty(), "{status}");
    }
}

#[test]
fn a_missing_or_unsendable_key_is_an_error_and_curl_never_runs() {
    for key in [None, Some(String::new()), Some("  ".into())] {
        let e = JevJudge::with_key(key).unwrap_err();
        assert!(
            e.what.contains("TYPESAFE_API_KEY") || e.fix.contains("TYPESAFE_API_KEY"),
            "{e}"
        );
    }
    for bad in ["a\"b", "a\\b", "a\nb", "a\rb", "a\0b"] {
        assert!(JevJudge::with_key(Some(bad.into())).is_err(), "{bad:?}");
    }
}

#[test]
fn a_null_byte_is_refused_and_long_text_is_cut() {
    let d = tmp("text");
    judge(&d, BODY, 200)
        .judge("x".repeat(100_000).as_str())
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&read(&d, "body")).unwrap();
    assert_eq!(v["state"].as_str().unwrap().chars().count(), 8_000);
    let e = judge(&tmp("nul"), BODY, 200).judge("a\0b").unwrap_err();
    assert!(e.to_string().contains("null"), "{e}");
}

#[test]
fn output_that_is_not_the_expected_json_is_an_error_never_a_no() {
    for reply in ["not json", "{\"answers\":{}}"] {
        let d = tmp("bad");
        assert!(judge(&d, reply, 200).judge("x").is_err(), "{reply}");
    }
}

#[test]
fn a_call_that_runs_too_long_is_killed_and_a_missing_curl_says_so() {
    let d = tmp("slow");
    let mut j = JevJudge::with_key(Some(KEY.into())).unwrap();
    // `exec`, so the kill ends the sleeper itself, not just its shell (an orphan can hold another
    // test's pipes open, #169).
    j.curl = fake(&d, "{}", 200, "exec sleep 3002");
    j.timeout = Duration::from_millis(400);
    let started = std::time::Instant::now();
    let e = j.judge("x").unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(e.what.contains("did not answer"), "{e}");
    igris_core::testdir::no_process_runs("sleep 3002");
    let mut j = JevJudge::with_key(Some(KEY.into())).unwrap();
    j.curl = PathBuf::from("/nonexistent/curl");
    let e = j.judge("x").unwrap_err();
    assert!(e.what.contains("curl"), "{e}");
}

#[test]
fn curl_is_told_first_to_ignore_the_users_curlrc() {
    // A `.curlrc` can switch off certificate checks, trace the request or add a second URL, and
    // curl reads it even with `--config -`. `-q` must be the very first argument.
    let d = tmp("curlrc");
    judge(&d, BODY, 200).judge("x").unwrap();
    assert_eq!(read(&d, "args").lines().next(), Some("-q"));
}

#[test]
fn a_helper_that_keeps_the_pipe_open_cannot_stretch_the_time_limit() {
    // curl exits, but a child it started still holds stdout: waiting for the pipe to close would
    // wait for that child, not for the limit.
    let d = tmp("orphan");
    let mut j = JevJudge::with_key(Some(KEY.into())).unwrap();
    j.curl = fake(&d, BODY, 200, "sleep 30 &");
    j.timeout = Duration::from_secs(1);
    let started = std::time::Instant::now();
    let r = j.judge("x");
    // The limit is 1 s plus 5 s of grace, so 6 s is the deadline itself. Waiting for the helper
    // takes 30 s; 20 s tells the two apart and leaves a slow runner room (#298).
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "took {:?}",
        started.elapsed()
    );
    assert!(r.is_err(), "an answer that never finished is not an answer");
}
