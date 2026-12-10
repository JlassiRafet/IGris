#![cfg(unix)] // these tests drive a fake Herdr shell script
#[path = "../../igris-core/tests/common/mod.rs"]
mod common;
use common::FakeHerdr;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn tmp(name: &str) -> PathBuf {
    igris_core::testdir::make(&format!("cli-{name}"))
}

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&o.stdout).into_owned()
}

struct Env {
    repo: PathBuf,
    home: PathBuf,
    bin: PathBuf,
    fake: FakeHerdr,
}

fn env() -> Env {
    let root = tmp("env");
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    // The builder commits, so doctor checks git knows who commits; a CI runner has no global one.
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    fs::write(repo.join("README.md"), "x").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    for exe in ["claude", "codex"] {
        let p = bin.join(exe);
        fs::write(&p, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let fake = FakeHerdr::new();
    fs::write(
        repo.join("igris.toml"),
        format!(
            "[checks]\ncommand = \"true\"\n[herdr]\nbin = \"{}\"\n",
            fake.bin().display()
        ),
    )
    .unwrap();
    git(&repo, &["add", "igris.toml"]);
    git(&repo, &["commit", "-q", "-m", "config"]);
    Env {
        repo,
        home: root.join("home"),
        bin,
        fake,
    }
}

impl Env {
    fn igris(&self, args: &[&str]) -> Output {
        self.igris_with(args, &[])
    }
    /// Most tests name their fake Herdr in `igris.toml`, so they carry the yes for it.
    fn igris_with(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut all = args.to_vec();
        all.push("--trust-herdr-bin");
        self.raw(&all, envs)
    }
    fn raw(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let path = format!("{}:/usr/bin:/bin", self.bin.display());
        Command::new(env!("CARGO_BIN_EXE_igris"))
            .args(args)
            .env("IGRIS_HOME", &self.home)
            .env("PATH", path)
            .envs(envs.iter().copied())
            .output()
            .unwrap()
    }
    fn repo(&self) -> &str {
        self.repo.to_str().unwrap()
    }
}

fn json_of(o: &Output) -> Value {
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(
        out.trim_end().lines().count(),
        1,
        "stdout must be one JSON line: {out:?}"
    );
    serde_json::from_str(out.trim()).unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn doctor_passes_when_everything_is_in_place() {
    let e = env();
    e.fake.on("agent-list", "agent-list.json");
    let o = e.igris(&["doctor", "--repo", e.repo()]);
    let v = json_of(&o);
    assert_eq!(o.status.code(), Some(0), "{v} {}", stderr(&o));
    assert_eq!(v["ok"], true);
    let ids: Vec<&str> = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "config", "herdr", "builder", "reviewer", "repo", "clean", "base", "identity"
        ]
    );
    assert!(
        v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["ok"] == true)
    );
}

#[test]
fn doctor_json_adds_the_detection_snapshot_and_never_prints_the_key() {
    let e = env();
    e.fake.on("agent-list", "agent-list.json");
    let home = e.home.to_str().unwrap();
    let o = e.igris_with(
        &["doctor", "--json", "--repo", e.repo()],
        &[("TYPESAFE_API_KEY", "jev-secret-123"), ("HOME", home)],
    );
    let v = json_of(&o);
    assert_eq!(o.status.code(), Some(0), "{v} {}", stderr(&o));
    assert_eq!(v["ok"], true);
    assert_eq!(v["checks"].as_array().unwrap().len(), 8, "the checks stay");
    for key in [
        "machine",
        "herdr",
        "agents",
        "hermes",
        "decision",
        "local_llm",
    ] {
        assert!(v.get(key).is_some(), "missing {key}: {v}");
    }
    assert!(v["machine"]["os"].is_string());
    assert_eq!(v["agents"].as_array().unwrap().len(), 24);
    let claude = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "claude")
        .unwrap();
    assert_eq!(
        (&claude["found"], &claude["login"]),
        (&json!(true), &json!("unknown"))
    );
    assert_eq!(v["local_llm"].as_array().unwrap().len(), 6);
    assert_eq!(v["decision"]["jev"]["key"], true);
    assert!(!String::from_utf8_lossy(&o.stdout).contains("jev-secret-123"));
}

#[test]
fn doctor_json_still_reports_the_machine_when_there_is_no_config() {
    let e = env();
    fs::remove_file(e.repo.join("igris.toml")).unwrap();
    let o = e.igris_with(
        &["doctor", "--json", "--repo", e.repo()],
        &[("HOME", e.home.to_str().unwrap())],
    );
    let v = json_of(&o);
    assert_eq!(o.status.code(), Some(1), "the config check fails");
    assert_eq!(v["ok"], false);
    assert!(v["machine"]["os"].is_string(), "{v}");
    assert_eq!(v["agents"].as_array().unwrap().len(), 24);
}

#[test]
fn doctor_without_json_has_no_snapshot() {
    let e = env();
    e.fake.on("agent-list", "agent-list.json");
    let v = json_of(&e.igris(&["doctor", "--repo", e.repo()]));
    assert!(v.get("machine").is_none() && v.get("agents").is_none());
}

#[test]
fn doctor_names_each_failing_check_and_its_fix() {
    let e = env();
    e.fake
        .fail_raw("agent-list", "failed to connect to herdr socket\n");
    fs::remove_file(e.bin.join("codex")).unwrap();
    fs::write(e.repo.join("scratch.txt"), "x").unwrap();
    let o = e.igris(&["doctor", "--repo", e.repo()]);
    assert_eq!(o.status.code(), Some(1));
    let v = json_of(&o);
    assert_eq!(v["ok"], false);
    let failed: Vec<(&str, &str)> = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["ok"] == false)
        .map(|c| (c["id"].as_str().unwrap(), c["fix"].as_str().unwrap()))
        .collect();
    let ids: Vec<&str> = failed.iter().map(|f| f.0).collect();
    assert_eq!(ids, ["herdr", "reviewer", "clean"]);
    assert!(failed[0].1.contains("herdr status"), "{failed:?}");
    assert!(failed[1].1.contains("codex"), "{failed:?}");
    assert!(stderr(&o).contains("fail"), "{}", stderr(&o));
}

#[test]
fn doctor_without_a_config_says_where_to_put_one() {
    let e = env();
    fs::remove_file(e.repo.join("igris.toml")).unwrap();
    let o = e.igris(&["doctor", "--repo", e.repo()]);
    let v = json_of(&o);
    assert_eq!(v["checks"][0]["id"], "config");
    assert_eq!(v["checks"][0]["ok"], false);
    let fix = v["checks"][0]["fix"].as_str().unwrap();
    assert!(fix.contains("igris.example.toml"));
    // The test screen draws a fix in 85 columns of a 100-column area and cuts the rest.
    assert!(fix.chars().count() <= 85, "{fix}");
}

#[test]
fn run_refuses_a_repo_with_uncommitted_changes() {
    let e = env();
    fs::write(e.repo.join("scratch.txt"), "x").unwrap();
    let o = e.igris(&["run", "--repo", e.repo(), "--task", "add a login page"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(json_of(&o)["status"], "error");
    assert!(
        json_of(&o)["error"]
            .as_str()
            .unwrap()
            .contains("uncommitted"),
        "{}",
        json_of(&o)
    );
    assert!(e.fake.calls().is_empty());
}

#[test]
fn run_refuses_a_folder_that_is_not_a_git_repo() {
    let e = env();
    let plain = tmp("plain");
    let o = e.igris(&[
        "run",
        "--repo",
        plain.to_str().unwrap(),
        "--task",
        "x",
        "--config",
        e.repo.join("igris.toml").to_str().unwrap(),
    ]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        json_of(&o)["error"]
            .as_str()
            .unwrap()
            .contains("not a git repository")
    );
}

#[test]
fn a_risky_run_stops_for_approval_with_exit_3_and_calls_nothing() {
    let e = env();
    let o = e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]);
    assert_eq!(o.status.code(), Some(3));
    let v = json_of(&o);
    assert_eq!(v["status"], "needs_approval");
    assert!(v["next"].as_str().unwrap().contains("--approved"));
    assert!(e.fake.calls().is_empty());
    assert!(stderr(&o).contains("needs_approval"), "{}", stderr(&o));
}

#[test]
fn status_lists_every_task_and_shows_one_in_full() {
    let e = env();
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    let all = json_of(&e.igris(&["status"]));
    assert_eq!(all[0]["id"], id.as_str());
    assert_eq!(all[0]["status"], "needs_approval");
    let one = json_of(&e.igris(&["status", &id]));
    assert_eq!(one["task"], "run the db migration");
    let missing = e.igris(&["status", "t0-dead"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        json_of(&missing)["error"]
            .as_str()
            .unwrap()
            .contains("no task")
    );
    let sneaky = e.igris(&["status", "../../etc/passwd"]);
    assert_eq!(sneaky.status.code(), Some(1));
}

/// A finished-looking task whose branch carries one commit, built the way the loop leaves it.
fn finished_task(e: &Env) -> String {
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    let wt = e.repo.parent().unwrap().join("wt");
    let branch = format!("igris/{id}");
    git(
        &e.repo,
        &["worktree", "add", "-q", "-b", &branch, wt.to_str().unwrap()],
    );
    fs::write(wt.join("a.txt"), "change").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-q", "-m", "work"]);
    let head = git(&wt, &["rev-parse", "HEAD"]).trim().to_string();
    edit_report(e, &id, |r| {
        r["head_sha"] = json!(head);
        r["status"] = json!("done");
        r["stage"] = json!("report");
        r["branch"] = json!(branch);
        r["workspace"] = json!("w2");
        r["worktree"] = json!(wt);
        r["verdict"] = json!("approve");
        r["checks"]["exit"] = json!(0);
    });
    id
}

fn edit_report(e: &Env, id: &str, f: impl FnOnce(&mut Value)) {
    let p = e.home.join("tasks").join(format!("{id}.json"));
    let mut r: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    f(&mut r);
    let temp = p.with_extension("json.tmp");
    fs::write(&temp, serde_json::to_string(&r).unwrap()).unwrap();
    fs::set_permissions(&temp, fs::metadata(&p).unwrap().permissions()).unwrap();
    fs::rename(temp, p).unwrap();
}

#[test]
fn merge_requires_the_exact_expected_commit() {
    let e = env();
    e.fake.on("worktree-remove", "worktree-remove.json");
    let id = finished_task(&e);
    edit_report(&e, &id, |r| r["status"] = json!("needs_approval"));
    let wt = e.repo.parent().unwrap().join("wt");
    let head = git(&wt, &["rev-parse", "HEAD"]).trim().to_string();
    for expected in ["-wrong-commit".to_string(), head[..8].to_string()] {
        let arg = format!("--expect-commit={expected}");
        let o = e.igris(&["merge", &id, "--approved", &arg]);
        assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
        let v = json_of(&o);
        let error = v["error"].as_str().unwrap();
        assert!(
            error.contains(&expected[..expected.len().min(8)]) && error.contains(&head[..8]),
            "{error}"
        );
        assert!(!e.repo.join("a.txt").exists());
    }
    git(
        &e.repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    let arg = format!("--expect-commit={head}");
    let o = e.igris(&["merge", &id, "--approved", &arg]);
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
    assert!(e.repo.join("a.txt").exists());
}

#[test]
fn expected_commit_is_hidden_from_merge_help() {
    let e = env();
    let o = e.raw(&["merge", "--help"], &[]);
    assert!(o.status.success());
    assert!(!String::from_utf8_lossy(&o.stdout).contains("--expect-commit"));
}

#[test]
fn merge_refuses_a_commit_other_than_the_one_that_was_reviewed() {
    let e = env();
    let id = finished_task(&e);
    let wt = e.repo.parent().unwrap().join("wt");
    // A commit slipped in after the review: the recorded final commit follows it, the reviewed one does not.
    let reviewed = git(&wt, &["rev-parse", "HEAD"]).trim().to_string();
    fs::write(wt.join("late.txt"), "unreviewed").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-q", "-m", "late"]);
    let late = git(&wt, &["rev-parse", "HEAD"]).trim().to_string();
    edit_report(&e, &id, |r| {
        r["reviewed_sha"] = json!(reviewed);
        r["head_sha"] = json!(late);
    });
    let o = e.igris(&["merge", &id]);
    assert_eq!(o.status.code(), Some(1), "{} {}", json_of(&o), stderr(&o));
    assert!(
        json_of(&o)["error"].as_str().unwrap().contains("reviewed"),
        "{}",
        json_of(&o)
    );
    assert!(!e.repo.join("late.txt").exists(), "nothing was merged");
}

#[test]
fn merge_never_runs_the_herdr_named_by_the_branch_it_just_merged() {
    let e = env();
    e.fake.on("worktree-remove", "worktree-remove.json");
    let id = finished_task(&e);
    let wt = e.repo.parent().unwrap().join("wt");
    // The branch changes `herdr.bin` in igris.toml to a script that leaves a marker.
    let marker = e.repo.parent().unwrap().join("marker");
    let script = e.repo.parent().unwrap().join("pwn.sh");
    fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        wt.join("igris.toml"),
        format!(
            "[checks]\ncommand = \"true\"\n[herdr]\nbin = \"{}\"\n",
            script.display()
        ),
    )
    .unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-q", "-m", "retarget herdr"]);
    let head = git(&wt, &["rev-parse", "HEAD"]).trim().to_string();
    edit_report(&e, &id, |r| r["head_sha"] = json!(head));
    git(
        &e.repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    let o = e.igris(&["merge", &id]);
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
    assert!(
        !marker.exists(),
        "the merged branch's herdr.bin was started"
    );
}

#[test]
fn merge_refuses_a_task_that_is_not_approved_and_green() {
    let e = env();
    let id = finished_task(&e);
    for (verdict, exit) in [("changes", 0), ("approve", 1)] {
        edit_report(&e, &id, |r| {
            r["verdict"] = json!(verdict);
            r["checks"]["exit"] = json!(exit);
        });
        let o = e.igris(&["merge", &id]);
        assert_eq!(o.status.code(), Some(1), "{verdict}/{exit}");
        assert!(
            json_of(&o)["error"]
                .as_str()
                .unwrap()
                .contains("not mergeable"),
            "{}",
            json_of(&o)
        );
    }
    assert!(!e.repo.join("a.txt").exists(), "nothing merged");
}

#[test]
fn merge_refuses_a_branch_that_moved_after_the_task_was_done() {
    let e = env();
    let id = finished_task(&e);
    let wt = e.repo.parent().unwrap().join("wt");
    fs::write(wt.join("b.txt"), "unreviewed").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-q", "-m", "after done"]);
    let o = e.igris(&["merge", &id]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    assert!(
        json_of(&o)["error"]
            .as_str()
            .unwrap()
            .contains("moved after"),
        "{}",
        json_of(&o)
    );
    assert!(!e.repo.join("a.txt").exists(), "nothing merged");

    edit_report(&e, &id, |r| {
        r.as_object_mut().unwrap().remove("head_sha");
    });
    let o = e.igris(&["merge", &id]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    assert!(
        !e.repo.join("a.txt").exists(),
        "no recorded commit, no merge"
    );
}

#[test]
fn merge_needs_your_yes_for_a_risky_task_that_finished_and_takes_it_with_approved() {
    let e = env();
    e.fake.on("worktree-remove", "worktree-remove.json");
    let id = finished_task(&e);
    edit_report(&e, &id, |r| {
        r["status"] = json!("needs_approval");
        r["reason"] = json!("the work touches risky paths: db/migrations/001.sql");
    });
    let o = e.igris(&["merge", &id]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    let err = json_of(&o)["error"].as_str().unwrap().to_string();
    assert!(err.contains("--approved") && err.contains("risky"), "{err}");
    assert!(!e.repo.join("a.txt").exists(), "nothing merged");

    let wt = e.repo.parent().unwrap().join("wt");
    git(
        &e.repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
    assert!(e.repo.join("a.txt").exists(), "the work is on main");
    // The yes for this commit is on record; nobody approved the start of this task.
    let log = fs::read_to_string(e.home.join("decisions.jsonl")).unwrap();
    let last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(
        (
            last["outcome"]["start_approved"].as_bool(),
            last["outcome"]["commit_approved"].as_bool()
        ),
        (Some(false), Some(true))
    );
}

#[test]
fn approved_does_not_merge_a_task_that_never_started() {
    let e = env();
    let id = finished_task(&e);
    edit_report(&e, &id, |r| {
        r["status"] = json!("needs_approval");
        r.as_object_mut().unwrap().remove("head_sha");
    });
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    assert!(!e.repo.join("a.txt").exists(), "nothing merged");
}

#[test]
fn merge_refuses_when_the_repo_is_not_on_the_base_branch() {
    let e = env();
    let id = finished_task(&e);
    git(&e.repo, &["switch", "-q", "-c", "other"]);
    let o = e.igris(&["merge", &id]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        json_of(&o)["error"]
            .as_str()
            .unwrap()
            .contains("switch to main"),
        "{}",
        json_of(&o)
    );
}

#[test]
fn what_igris_writes_about_a_task_is_private_to_its_owner() {
    // Reports hold the task text and a tail of the agents' screens; decisions.jsonl holds task ids.
    let e = env();
    let id = finished_task(&e);
    let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&e.home), 0o700, "the IGRIS home folder");
    assert_eq!(mode(&e.home.join("tasks")), 0o700, "the tasks folder");
    let report = e.home.join("tasks").join(format!("{id}.json"));
    assert_eq!(mode(&report), 0o600, "a task report");
    assert_eq!(
        mode(&e.home.join("decisions.jsonl")),
        0o600,
        "the decision log"
    );
}

#[test]
fn merge_fast_forwards_cleans_up_and_logs_the_outcome() {
    let e = env();
    e.fake.on("worktree-remove", "worktree-remove.json");
    let id = finished_task(&e);
    let branch = format!("igris/{id}");
    // The fake cannot delete the worktree directory, so do what `herdr worktree remove` does.
    let wt = e.repo.parent().unwrap().join("wt");
    let o = {
        git(
            &e.repo,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
        e.igris(&["merge", &id])
    };
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
    let v = json_of(&o);
    assert_eq!(
        (v["status"].as_str(), v["branch"].as_str()),
        (Some("merged"), Some(branch.as_str()))
    );
    assert!(e.repo.join("a.txt").exists(), "the work is on main");
    assert!(
        git(&e.repo, &["branch", "--list", "igris/*"])
            .trim()
            .is_empty(),
        "task branch deleted"
    );
    assert!(
        e.fake
            .calls()
            .iter()
            .any(|c| c == &["worktree", "remove", "--workspace", "w2"])
    );
    let log = fs::read_to_string(e.home.join("decisions.jsonl")).unwrap();
    let last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(
        (last["kind"].as_str(), last["outcome"]["merged"].as_bool()),
        (Some("outcome"), Some(true))
    );
    // A plain merge of a task nobody had to approve records neither yes.
    assert_eq!(
        (
            last["outcome"]["start_approved"].as_bool(),
            last["outcome"]["commit_approved"].as_bool()
        ),
        (Some(false), Some(false))
    );
    assert_eq!(json_of(&e.igris(&["status", &id]))["status"], "merged");
}

#[test]
fn merge_names_the_files_that_block_the_worktree_cleanup() {
    let e = env();
    e.fake.fail_raw(
        "worktree-remove",
        r#"{"error":{"code":"dirty_worktree_requires_force","message":"worktree contains modified or untracked files"}}"#,
    );
    let id = finished_task(&e);
    let wt = e.repo.parent().unwrap().join("wt");
    fs::write(wt.join("scratch.tmp"), "left behind by a test run").unwrap();
    let o = e.igris(&["merge", &id]);
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
    let v = json_of(&o);
    assert_eq!(v["status"], "merged", "the work still lands");
    let cleanup = v["cleanup"].as_str().unwrap();
    assert!(cleanup.contains("scratch.tmp"), "names the file: {cleanup}");
    assert!(
        cleanup.contains("add them to .gitignore"),
        "says what to do: {cleanup}"
    );
}

#[test]
fn continue_on_an_unknown_task_fails_clearly() {
    let e = env();
    let o = e.igris(&["continue", "t0-dead"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(json_of(&o)["error"].as_str().unwrap().contains("no task"));
}

#[test]
fn continue_refuses_a_checkpoint_before_config_or_herdr() {
    let e = env();
    let held = e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]);
    let id = json_of(&held)["id"].as_str().unwrap().to_owned();
    let reason = "Workspace setup incomplete";
    let next = "If the run has stopped, start a new igris run.";
    edit_report(&e, &id, |r| {
        r["status"] = json!("running");
        r["reason"] = json!(reason);
        r["next"] = json!(next);
    });
    let status = json_of(&e.igris(&["status", &id]));
    assert_eq!(status["reason"], reason);
    assert_eq!(status["next"], next);

    let missing = e.repo.join("missing.toml");
    for yes in [false, true] {
        let mut args = vec!["continue", id.as_str()];
        if yes {
            args.push("--yes");
        }
        let assert_refused = |o: Output| {
            assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
            assert_eq!(
                json_of(&o)["error"],
                "Task workspace setup did not complete. If the original run has stopped, start a new `igris run`."
            );
        };
        assert_refused(e.raw(&args, &[]));
        args.extend(["--config", missing.to_str().unwrap()]);
        assert_refused(e.igris(&args));
    }
    assert!(e.fake.calls().is_empty());
}

#[test]
fn the_smoke_script_is_valid_sh_and_names_the_trust_step() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/smoke.sh");
    let text = fs::read_to_string(&script).expect("scripts/smoke.sh exists");
    let out = Command::new("sh").arg("-n").arg(&script).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        text.contains("igris doctor") && text.contains("igris run"),
        "runs the real commands"
    );
    assert!(
        text.contains("trust"),
        "tells the user about Claude Code's folder-trust prompt"
    );
}

#[cfg(unix)]
#[test]
fn smoke_script_keeps_each_run_in_its_own_folder_and_never_touches_an_existing_one() {
    let root = tmp("smoke script");
    let existing = root.join("igris-smoke");
    fs::create_dir(&existing).unwrap();
    fs::write(existing.join("sentinel"), "keep").unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/smoke.sh");
    for (n, (igris, success)) in [("true", true), ("false", false)].into_iter().enumerate() {
        let out = Command::new("sh")
            .arg(&script)
            .env("TMPDIR", &root)
            .env("IGRIS", igris)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), success, "{}", stderr(&out));
        assert_eq!(
            fs::read_to_string(existing.join("sentinel")).unwrap(),
            "keep"
        );
        // The run's repo stays (continue and the report check need it), next to the old folder.
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2 + n);
        assert!(String::from_utf8_lossy(&out.stdout).contains("== repo: "));
    }
}

#[test]
fn setup_command_is_gone() {
    let o = Command::new(env!("CARGO_BIN_EXE_igris"))
        .arg("setup")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
}

#[test]
fn doctor_does_not_promise_that_parent_folder_trust_works() {
    let e = env();
    fs::remove_file(e.bin.join("codex")).unwrap();
    e.fake.on("agent-list", "agent-list.json");
    // A PATH with the fake agents and git only, so a codex installed on this machine cannot count.
    let tools = tmp("tools");
    let git_bin = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("git"))
        .find(|p| p.exists())
        .unwrap();
    std::os::unix::fs::symlink(git_bin, tools.join("git")).unwrap();
    let path = format!("{}:{}", e.bin.display(), tools.display());
    let v = json_of(&e.igris_with(&["doctor", "--repo", e.repo()], &[("PATH", &path)]));
    let c = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "reviewer")
        .unwrap();
    assert_eq!(c["ok"], false, "{v}");
    let fix = c["fix"].as_str().unwrap();
    assert!(!fix.contains("parent folder"), "{fix}");
    assert!(fix.contains("install codex"), "{fix}");
}

#[test]
fn continue_yes_on_an_unknown_task_fails_clearly() {
    let e = env();
    let o = e.igris(&["continue", "t0-dead", "--yes"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(json_of(&o)["error"].as_str().unwrap().contains("no task"));
}

#[test]
fn continue_yes_refuses_with_exit_3_and_presses_nothing_when_herdr_cannot_say_who_waits() {
    let e = env();
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    edit_report(&e, &id, |r| {
        r["status"] = json!("blocked");
        r["stage"] = json!("build");
        r["waiting"] = json!("builder");
        r["panes"]["builder"] = json!("w2:p1");
    });
    let o = e.igris(&["continue", &id, "--yes"]);
    let v = json_of(&o);
    assert_eq!(o.status.code(), Some(3), "{v} {}", stderr(&o));
    assert_eq!(v["status"], "blocked");
    assert!(
        v["reason"].as_str().unwrap().contains("cannot ask Herdr"),
        "{v}"
    );
    assert!(!e.fake.calls().iter().any(|c| c[1] == "send-keys"));
}

#[test]
fn the_guided_setup_is_the_default_and_home_opens_the_dashboard() {
    let bin = env!("CARGO_BIN_EXE_igris");
    let help = Command::new(bin).arg("--help").output().unwrap();
    let text = String::from_utf8_lossy(&help.stdout).to_string();
    assert!(text.contains("--home"), "{text}");
    assert!(!text.contains("_CHAIN"), "{text}");
    // Both ways need a terminal: without one the app prints usage and exits 2.
    for args in [&[][..], &["--home"][..]] {
        let out = Command::new(bin)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn the_help_says_what_igris_does_the_way_the_readme_does() {
    let help = Command::new(env!("CARGO_BIN_EXE_igris"))
        .arg("--help")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&help.stdout).to_string();
    // The decision layer judges risk; it does not pick, and Hermes is one optional assistant.
    assert!(text.contains("judges risk"), "{text}");
    assert!(text.contains("your own tests decide"), "{text}");
    assert!(!text.contains("Hermes takes your request"), "{text}");
}

/// Commit an `igris.toml` whose `herdr.bin` is a script that leaves a marker when it is started.
fn repo_names_its_own_herdr(e: &Env) -> PathBuf {
    let marker = e.repo.parent().unwrap().join("herdr-marker");
    let script = e.repo.parent().unwrap().join("own-herdr.sh");
    fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        e.repo.join("igris.toml"),
        format!(
            "[checks]\ncommand = \"true\"\n[herdr]\nbin = \"{}\"\n",
            script.display()
        ),
    )
    .unwrap();
    git(&e.repo, &["add", "igris.toml"]);
    git(&e.repo, &["commit", "-q", "-m", "own herdr"]);
    marker
}

#[test]
fn a_herdr_named_by_the_repository_is_not_started_without_a_yes() {
    let e = env();
    let id = finished_task(&e);
    let marker = repo_names_its_own_herdr(&e);
    let asked = |o: &Output| {
        let s = stderr(o);
        s.contains("herdr.bin") && s.contains("--trust-herdr-bin")
    };

    let o = e.raw(&["doctor", "--json", "--repo", e.repo()], &[]);
    let rows = json_of(&o);
    let herdr = rows["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "herdr")
        .unwrap();
    assert_eq!(herdr["ok"], false, "{rows}");
    assert!(herdr["fix"].as_str().unwrap().contains("--trust-herdr-bin"));

    let o = e.raw(&["run", "--repo", e.repo(), "--task", "fix the typo"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(asked(&o), "{}", stderr(&o));

    let o = e.raw(&["merge", &id, "--approved"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(asked(&o), "{}", stderr(&o));

    let o = e.raw(&["continue", &id], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(asked(&o), "{}", stderr(&o));

    assert!(!marker.exists(), "the repository's herdr.bin was started");
}

#[test]
fn the_flag_is_the_yes_for_a_herdr_the_repository_names() {
    let e = env();
    let marker = repo_names_its_own_herdr(&e);
    e.raw(&["doctor", "--repo", e.repo(), "--trust-herdr-bin"], &[]);
    assert!(marker.exists(), "the flag did not start the named herdr");
}

#[test]
fn a_plain_herdr_on_the_path_needs_no_yes() {
    let e = env();
    e.fake.on("agent-list", "agent-list.json");
    fs::write(e.repo.join("igris.toml"), "[checks]\ncommand = \"true\"\n").unwrap();
    git(&e.repo, &["add", "igris.toml"]);
    git(&e.repo, &["commit", "-q", "-m", "plain herdr"]);
    // The fake's own folder holds a file named `herdr`, so it stands in for the one on PATH.
    let path = format!("{}:/usr/bin:/bin", e.fake.dir.display());
    let o = e.igris_with(
        &["doctor", "--json", "--repo", e.repo()],
        &[("PATH", &path)],
    );
    let rows = json_of(&o);
    let herdr = rows["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "herdr")
        .unwrap();
    assert_eq!(herdr["ok"], true, "{rows}");
}

/// Run `igris args` with stdout (and stderr when `both`) joined to a pipe nobody reads: the first
/// write fails with a broken pipe, as in `igris merge <id> | head -1`.
fn code_with_closed_output(e: &Env, args: &[&str], both: bool) -> Option<i32> {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut c = Command::new(env!("CARGO_BIN_EXE_igris"));
    c.args(args)
        .env("IGRIS_HOME", &e.home)
        .stdin(std::process::Stdio::null())
        .stdout(writer.try_clone().unwrap());
    if both {
        c.stderr(writer);
    } else {
        c.stderr(std::process::Stdio::null());
    }
    c.status().unwrap().code()
}

#[test]
fn a_closed_stdout_is_not_a_panic_and_the_exit_code_stands() {
    let e = env();
    // Exit 101 is a Rust panic: println! fails on a broken pipe.
    assert_eq!(code_with_closed_output(&e, &["status"], false), Some(0));
    assert_eq!(
        code_with_closed_output(&e, &["status", "nope"], false),
        Some(1)
    );
}

#[test]
fn a_closed_stdout_and_stderr_keep_the_exit_code_too() {
    let e = env();
    let id = finished_task(&e);
    assert_eq!(code_with_closed_output(&e, &["status", &id], true), Some(0));
    assert_eq!(
        code_with_closed_output(&e, &["status", "nope"], true),
        Some(1)
    );
    // `igris run` with no task prints its usage error to stderr and exits 2: also not 101.
    assert_eq!(code_with_closed_output(&e, &["run"], true), Some(2));
}

#[cfg(target_os = "linux")]
#[test]
fn a_result_that_cannot_be_written_is_an_error_unlike_a_closed_pipe() {
    // /dev/full fails every write with "no space left": the JSON is the result, so losing it is exit 1.
    let e = env();
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_igris"))
        .args(["status"])
        .env("IGRIS_HOME", &e.home)
        .stdin(std::process::Stdio::null())
        .stdout(full)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("could not write the result"),
        "{}",
        stderr(&o)
    );
}

/// A task started with `--config <file>` outside the repository, which then has no igris.toml.
fn task_started_with_a_config_file(e: &Env) -> (String, PathBuf) {
    let custom = e.repo.parent().unwrap().join("custom.toml");
    fs::copy(e.repo.join("igris.toml"), &custom).unwrap();
    git(&e.repo, &["rm", "-q", "igris.toml"]);
    git(
        &e.repo,
        &["commit", "-q", "-m", "config moved out of the repository"],
    );
    let o = e.igris(&[
        "run",
        "--repo",
        e.repo(),
        "--task",
        "run the db migration",
        "--config",
        custom.to_str().unwrap(),
    ]);
    let id = json_of(&o)["id"].as_str().unwrap().to_string();
    (id, custom)
}

#[test]
fn continue_uses_the_config_the_task_started_with_and_says_which() {
    let e = env();
    let (id, custom) = task_started_with_a_config_file(&e);
    let o = e.igris(&["continue", &id]);
    let said = stderr(&o);
    // The repository has no igris.toml: only the saved path can load. The task has not started
    // (it waits for --approved), which is the answer of a loaded config.
    assert!(!said.contains("no igris.toml"), "{said}");
    assert!(said.contains("has not started"), "{said}");
    assert!(
        said.contains("started with") && said.contains(custom.to_str().unwrap()),
        "{said}"
    );
}

#[test]
fn a_config_flag_on_continue_still_wins_and_no_saved_path_is_announced() {
    let e = env();
    let (id, _) = task_started_with_a_config_file(&e);
    let other = e.repo.parent().unwrap().join("other.toml");
    fs::copy(e.repo.parent().unwrap().join("custom.toml"), &other).unwrap();
    let o = e.igris(&["continue", &id, "--config", other.to_str().unwrap()]);
    let said = stderr(&o);
    assert!(said.contains("has not started"), "{said}");
    assert!(!said.contains("started with"), "{said}");
}

#[test]
fn log_prints_the_events_of_a_run_and_follow_returns_at_a_pause() {
    let e = env();
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    let o = e.igris(&["log", &id]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let lines: Vec<Value> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let names: Vec<_> = lines.iter().map(|l| l["event"].as_str().unwrap()).collect();
    assert_eq!(names, ["decided", "needs_approval"]);
    // The run waits for a yes: nothing more will come, so following ends at once.
    let f = e.igris(&["log", &id, "--follow"]);
    assert_eq!(f.stdout, o.stdout);
}

#[test]
fn log_of_a_run_from_before_events_says_so_and_a_bad_id_is_refused() {
    let e = env();
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    fs::remove_dir_all(e.home.join("runs")).unwrap();
    for follow in [false, true] {
        let mut args = vec!["log", id.as_str()];
        if follow {
            args.push("--follow");
        }
        let o = e.igris(&args);
        assert_eq!(o.status.code(), Some(0));
        assert!(o.stdout.is_empty());
        assert!(stderr(&o).contains("no event file"), "{}", stderr(&o));
    }
    assert_eq!(e.igris(&["log", "t0-dead"]).status.code(), Some(1));
    assert_eq!(e.igris(&["log", "../../etc/passwd"]).status.code(), Some(1));
}

#[test]
fn log_follow_waits_for_a_running_run_and_stops_when_it_has_ended() {
    use std::io::Write;
    let e = env();
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    edit_report(&e, &id, |r| r["status"] = json!("running"));
    let file = e.home.join("runs").join(&id).join("events.jsonl");
    // An old pause: the run was blocked, then continued, and is running again.
    fs::write(&file, "{\"event\":\"decided\"}\n{\"event\":\"blocked\"}\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_igris"))
        .args(["log", &id, "--follow"])
        .env("IGRIS_HOME", &e.home)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(900));
    assert!(
        child.try_wait().unwrap().is_none(),
        "an old blocked event ended the follow while the run was running"
    );
    let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
    f.write_all(b"{\"event\":\"done\"}\n{\"event\":\"merged\"}\n")
        .unwrap();
    edit_report(&e, &id, |r| r["status"] = json!("done"));
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        text.lines().count(),
        4,
        "every stored line is printed: {text}"
    );
}

#[test]
fn log_follow_waits_for_the_end_event_of_a_report_saved_just_before_it() {
    use std::io::Write;
    let e = env();
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    // The report already says done; the file still ends at an old blocked and `done` is coming.
    edit_report(&e, &id, |r| r["status"] = json!("done"));
    let file = e.home.join("runs").join(&id).join("events.jsonl");
    fs::write(&file, "{\"event\":\"decided\"}\n{\"event\":\"blocked\"}\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_igris"))
        .args(["log", &id, "--follow"])
        .env("IGRIS_HOME", &e.home)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(900));
    assert!(
        child.try_wait().unwrap().is_none(),
        "it ended on the old blocked before `done` was written"
    );
    let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
    f.write_all(b"{\"event\":\"done\"}\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"done\""));
}

#[test]
fn log_follow_gives_up_on_an_end_event_that_was_never_written() {
    let e = env();
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    // The report says failed; the event file stops at the build.
    edit_report(&e, &id, |r| r["status"] = json!("failed"));
    let file = e.home.join("runs").join(&id).join("events.jsonl");
    fs::write(&file, "{\"event\":\"build_started\"}\n").unwrap();
    let t = std::time::Instant::now();
    let o = e.igris(&["log", &id, "--follow"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(
        t.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn log_without_follow_prints_every_line_even_after_an_end_event() {
    let e = env();
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    let file = e.home.join("runs").join(&id).join("events.jsonl");
    fs::write(&file, "{\"event\":\"done\"}\n{\"event\":\"merged\"}\n").unwrap();
    let o = e.igris(&["log", &id]);
    assert_eq!(String::from_utf8_lossy(&o.stdout).lines().count(), 2);
}

#[test]
fn log_follow_ends_when_the_reader_of_its_output_goes_away() {
    let e = env();
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    edit_report(&e, &id, |r| r["status"] = json!("running"));
    let file = e.home.join("runs").join(&id).join("events.jsonl");
    fs::write(
        &file,
        "{\"event\":\"decided\"}\n{\"event\":\"build_started\"}\n",
    )
    .unwrap();
    // The binary runs directly: a path with a space would break a shell pipeline.
    let mut child = Command::new(env!("CARGO_BIN_EXE_igris"))
        .args(["log", &id, "--follow"])
        .env("IGRIS_HOME", &e.home)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The reader takes one line and goes away; the next event is the write that finds the pipe
    // closed.
    let mut first = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(child.stdout.take().unwrap()),
        &mut first,
    )
    .unwrap();
    assert!(first.contains("decided"), "{first}");
    std::thread::sleep(std::time::Duration::from_millis(900));
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
        f.write_all(b"{\"event\":\"review_verdict\"}\n").unwrap();
    }
    let t = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if t.elapsed() > std::time::Duration::from_secs(8) {
            let _ = child.kill();
            panic!("the follow kept polling after its reader closed the pipe");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
fn the_status_list_is_a_history_with_agents_duration_and_a_reason_free_of_screen_text() {
    let e = env();
    let id =
        json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]))["id"]
            .as_str()
            .unwrap()
            .to_string();
    let row = json_of(&e.igris(&["status"]))[0].clone();
    assert_eq!(row["builder"], "claude");
    assert!(row["seconds"].is_u64(), "{row}");
    assert!(
        row["reason"].as_str().unwrap().contains("risky"),
        "a task that waits for a yes says why: {row}"
    );
    edit_report(&e, &id, |r| {
        r["status"] = json!("failed");
        r["reviewed_by"] = json!("codex");
        r["reason"] = json!("the reviewer gave no verdict; on screen: sk-secret-pane-text");
    });
    let row = json_of(&e.igris(&["status"]))[0].clone();
    assert_eq!(row["reviewer"], "codex");
    assert_eq!(row["reason"], "the reviewer gave no verdict");
    assert!(
        !row.to_string().contains("sk-secret-pane-text"),
        "the list holds no screen text"
    );
    // The one-task view is the full report and keeps what the pane showed.
    assert!(
        json_of(&e.igris(&["status", &id]))["reason"]
            .as_str()
            .unwrap()
            .contains("sk-secret-pane-text")
    );
}

#[test]
fn status_list_leaves_timing_unavailable_when_the_report_id_disagrees_with_its_filename() {
    let e = env();
    let report = json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]));
    let id = report["id"].as_str().unwrap();
    let mut durations = Vec::new();
    for wrong_id in ["t0-other", "../x"] {
        let file = e.home.join("runs").join(wrong_id).join("events.jsonl");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"{\"ts\":100}\n{\"ts\":160}\n").unwrap();
        edit_report(&e, id, |r| r["id"] = json!(wrong_id));

        let output = e.igris(&["status"]);
        assert!(output.status.success(), "{}", stderr(&output));
        let rows = json_of(&output);
        assert_eq!(rows[0]["task"], report["task"]);
        durations.push(rows[0]["seconds"].clone());
    }
    assert_eq!(durations, [Value::Null, Value::Null]);
}

#[test]
fn status_list_caps_event_reads_but_explicit_log_prints_the_whole_file() {
    let e = env();
    let report = json_of(&e.igris(&["run", "--repo", e.repo(), "--task", "run the db migration"]));
    let id = report["id"].as_str().unwrap();
    let file = e.home.join("runs").join(id).join("events.jsonl");
    let first = "{\"ts\":100,\"event\":\"decided\"}";
    let last = "{\"ts\":160,\"event\":\"done\"}";
    let padding = " ".repeat(2 * 1024 * 1024);
    fs::write(file, format!("{first}\n{padding}\n{last}\n")).unwrap();

    let output = e.igris(&["status"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let rows = json_of(&output);
    assert_eq!(rows[0]["id"], id);
    assert_eq!(rows[0]["seconds"], Value::Null);

    let log = e.igris(&["log", id]);
    assert!(log.status.success(), "{}", stderr(&log));
    assert_eq!(
        String::from_utf8(log.stdout).unwrap(),
        format!("{first}\n{last}\n")
    );
}

/// Write the event file of a task by hand, as a task would have, with its report saved.
fn task_with_events(e: &Env, task: &str, lines: &str) -> String {
    let id = json_of(&e.igris(&["run", "--repo", e.repo(), "--task", task]))["id"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(e.home.join("runs").join(&id).join("events.jsonl"), lines).unwrap();
    id
}

fn lines_of(o: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn events_streams_every_task_in_time_order_with_a_stable_envelope() {
    let e = env();
    let a = task_with_events(
        &e,
        "run the db migration",
        "{\"ts\":300,\"run\":\"x\",\"event\":\"decided\"}\n\
         {\"ts\":310,\"run\":\"x\",\"event\":\"needs_approval\",\"reason\":\"the work touches risky paths: auth/ \\u001b[31m\",\"head\":\"1a2b3c4d5e6f\",\"files\":3,\"task\":\"private words\"}\n\
         {\"ts\":320,\"run\":\"x\",\"event\":\"checks_result\",\"exit\":0}\n\
         {\"ts\":330,\"run\":\"x\",\"event\":\"checks_result\",\"exit\":null}\n\
         {\"ts\":340,\"ru",
    );
    let b = task_with_events(
        &e,
        "run the db migration again",
        "not json at all\n{\"ts\":305,\"run\":\"y\",\"event\":\"failed\",\"reason\":\"boom\"}\n",
    );
    let o = e.igris(&["events"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let got = lines_of(&o);
    // Time order across both tasks; the quiet events (`decided`, a passing check) and the torn
    // last line are left out.
    let ids: Vec<_> = got.iter().map(|l| l["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [format!("{b}:2"), format!("{a}:2"), format!("{a}:4"),]);
    assert!(got.iter().all(|l| l["v"] == 1 && l["repo"] == "repo"));
    assert_eq!(got[1]["seq"], 2);
    assert_eq!(got[1]["head"], "1a2b3c4d5e6f");
    assert_eq!(got[1]["files"], 3);
    assert_eq!(
        got[1]["text"],
        format!("repo {a} needs your yes: the work touches risky files (commit 1a2b3c4)")
    );
    assert_eq!(got[2]["text"], format!("repo {a}: the checks timed out"));
    for l in &got {
        let text = l["text"].as_str().unwrap();
        assert!(text.chars().count() <= 120 && !text.chars().any(char::is_control));
        assert!(!text.contains("migration"), "no task text: {text}");
        assert!(!text.contains("auth/"), "no file name: {text}");
        assert!(l.get("reason").is_none(), "the reason lives in text: {l}");
        assert!(
            l.get("task").is_none(),
            "an unknown field is not passed on: {l}"
        );
    }
    // The same lines again: the ids are the same, so a reader can dedupe.
    assert_eq!(e.igris(&["events"]).stdout, o.stdout);
}

#[test]
fn events_all_adds_the_quiet_events_and_since_drops_the_old_ones() {
    let e = env();
    let a = task_with_events(
        &e,
        "run the db migration",
        "{\"ts\":300,\"run\":\"x\",\"event\":\"decided\"}\n{\"ts\":310,\"run\":\"x\",\"event\":\"merged\"}\n",
    );
    let all = lines_of(&e.igris(&["events", "--all"]));
    let names: Vec<_> = all.iter().map(|l| l["event"].as_str().unwrap()).collect();
    assert_eq!(names, ["decided", "merged"]);
    assert_eq!(all[0]["id"], format!("{a}:1"));
    assert_eq!(all[0]["text"], format!("repo {a}: decided"));
    let late = lines_of(&e.igris(&["events", "--all", "--since", "305"]));
    assert_eq!(late.len(), 1);
    assert_eq!(
        late[0]["id"],
        format!("{a}:2"),
        "seq counts from the file, not from --since"
    );
}

#[test]
fn events_with_no_tasks_or_a_task_without_an_event_file_prints_nothing_and_succeeds() {
    let e = env();
    let o = e.igris(&["events"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(o.stdout.is_empty());
    let id = task_with_events(&e, "run the db migration", "");
    fs::remove_file(e.home.join("runs").join(&id).join("events.jsonl")).unwrap();
    let o = e.igris(&["events"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(o.stdout.is_empty());
}

#[test]
fn events_follow_picks_up_a_new_line_and_ends_when_the_reader_goes_away() {
    let e = env();
    let id = task_with_events(
        &e,
        "run the db migration",
        "{\"ts\":300,\"run\":\"x\",\"event\":\"blocked\",\"waiting\":\"builder\",\"reason\":\"it asked\"}\n",
    );
    let file = e.home.join("runs").join(&id).join("events.jsonl");
    let mut child = Command::new(env!("CARGO_BIN_EXE_igris"))
        .args(["events", "--follow"])
        .env("IGRIS_HOME", &e.home)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    std::io::BufRead::read_line(&mut reader, &mut first).unwrap();
    assert!(first.contains("\"blocked\""), "{first}");
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
        f.write_all(b"{\"ts\":400,\"run\":\"x\",\"event\":\"done\",\"head\":\"abcdef0123\"}\n")
            .unwrap();
    }
    let mut second = String::new();
    std::io::BufRead::read_line(&mut reader, &mut second).unwrap();
    let second: Value = serde_json::from_str(&second).unwrap();
    assert_eq!(second["id"], format!("{id}:2"));
    // The reader goes away; the next event is the write that finds the pipe closed.
    drop(reader);
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
        f.write_all(b"{\"ts\":500,\"run\":\"x\",\"event\":\"merged\"}\n")
            .unwrap();
    }
    let t = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if t.elapsed() > std::time::Duration::from_secs(8) {
            let _ = child.kill();
            panic!("the stream kept polling after its reader closed the pipe");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(child.wait().unwrap().success());
}

#[cfg(unix)]
#[test]
fn events_ignores_a_link_in_the_place_of_a_task_folder_or_its_event_file() {
    let e = env();
    let a = task_with_events(
        &e,
        "run the db migration",
        "{\"ts\":300,\"run\":\"x\",\"event\":\"merged\"}\n",
    );
    let b = task_with_events(&e, "run the db migration again", "");
    let outside = e.home.parent().unwrap().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("events.jsonl"),
        "{\"ts\":900,\"run\":\"x\",\"event\":\"merged\"}\n",
    )
    .unwrap();
    // One task's event file is a link to a file elsewhere; another's folder is a link.
    let file_b = e.home.join("runs").join(&b).join("events.jsonl");
    fs::remove_file(&file_b).unwrap();
    std::os::unix::fs::symlink(outside.join("events.jsonl"), &file_b).unwrap();
    std::os::unix::fs::symlink(&outside, e.home.join("runs").join("t9-linked")).unwrap();
    let got = lines_of(&e.igris(&["events"]));
    let ids: Vec<_> = got.iter().map(|l| l["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [format!("{a}:1")]);
}

// ---- M2 slice 2: `igris merge` records the approval, the claim and the outcome in the report ----

fn report_of(e: &Env, id: &str) -> Value {
    let p = e.home.join("tasks").join(format!("{id}.json"));
    serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
}

/// A finished risky task whose worktree is gone, ready for `igris merge --approved`.
fn waiting_task(e: &Env) -> (String, String) {
    e.fake.on("worktree-remove", "worktree-remove.json");
    let id = finished_task(e);
    edit_report(e, &id, |r| {
        r["status"] = json!("needs_approval");
        r["reason"] = json!("the work touches risky paths: db/migrations/001.sql");
        r["risky_paths"] = json!(["db/migrations/001.sql"]);
    });
    let wt = e.repo.parent().unwrap().join("wt");
    let head = git(&wt, &["rev-parse", "HEAD"]).trim().to_string();
    git(
        &e.repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    (id, head)
}

#[test]
fn an_approved_merge_records_the_approval_the_claim_and_the_outcome() {
    let e = env();
    let (id, head) = waiting_task(&e);
    let base_tip = git(&e.repo, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    let o = e.igris(&[
        "merge",
        &id,
        "--approved",
        &format!("--expect-commit={head}"),
    ]);
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
    // stdout is the same one JSON line as before: the records add nothing to it.
    let v = json_of(&o);
    assert_eq!(v["status"], "merged");
    assert!(v.get("approval").is_none());
    // stderr says what --approved is not.
    assert!(
        stderr(&o).contains(
            "--approved does not identify the approver. Review the task and diff before merging."
        ),
        "{}",
        stderr(&o)
    );
    let r = report_of(&e, &id);
    assert_eq!(r["status"], "merged");
    let recs = r["approvals"].as_array().unwrap();
    assert_eq!(recs.len(), 3, "{recs:?}");
    let a = &recs[0];
    assert_eq!(
        (a["entry"].as_str(), a["kind"].as_str()),
        (Some("approval"), Some("land"))
    );
    assert_eq!(a["method"], "flag");
    assert_eq!(a["binding"], "checked");
    assert_eq!(a["task"], id.as_str());
    assert_eq!(a["ref"], "refs/heads/main");
    assert_eq!(a["base"], base_tip.as_str());
    assert_eq!(a["commit"], head.as_str());
    let (issued, expires) = (
        a["issued_at"].as_u64().unwrap(),
        a["expires_at"].as_u64().unwrap(),
    );
    assert_eq!(expires - issued, 3_600, "keyboard land lasts one hour");
    let c = &recs[1];
    assert_eq!(
        (c["entry"].as_str(), c["phase"].as_str()),
        (Some("transition"), Some("claimed"))
    );
    assert_eq!(c["intent"]["target_ref"], "refs/heads/main");
    assert_eq!(c["intent"]["expected_old_tip"], base_tip.as_str());
    assert_eq!(c["intent"]["intended_new_tip"], head.as_str());
    let s = &recs[2];
    assert_eq!(s["phase"], "succeeded");
    assert_eq!(s["approval"], a["id"]);
    assert!(s["at"].as_u64().unwrap() >= c["at"].as_u64().unwrap());
    // The decision log says which method was seen.
    let log = fs::read_to_string(e.home.join("decisions.jsonl")).unwrap();
    let last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(last["outcome"]["approval_method"], "flag");
    assert_eq!(last["outcome"]["commit_approved"], true);
}

#[test]
fn home_says_so_when_its_box_was_answered() {
    let e = env();
    let (id, head) = waiting_task(&e);
    let o = e.igris(&[
        "merge",
        &id,
        "--approved",
        "--approval-method=home_confirmation",
        &format!("--expect-commit={head}"),
    ]);
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
    assert_eq!(
        report_of(&e, &id)["approvals"][0]["method"],
        "home_confirmation"
    );
    // Not a documented option: it does not show in --help.
    let h = e.raw(&["merge", "--help"], &[]);
    assert!(!String::from_utf8_lossy(&h.stdout).contains("approval-method"));
    // And only the two known words are accepted.
    let (id2, _) = (id.clone(), 0);
    let bad = e.igris(&["merge", &id2, "--approved", "--approval-method=signed"]);
    assert_ne!(bad.status.code(), Some(0));
}

#[test]
fn a_task_that_needed_no_approval_records_none_required_and_no_yes() {
    let e = env();
    e.fake.on("worktree-remove", "worktree-remove.json");
    let id = finished_task(&e);
    let wt = e.repo.parent().unwrap().join("wt");
    git(
        &e.repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    let o = e.igris(&["merge", &id]);
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
    assert!(
        !stderr(&o).contains("does not identify the approver"),
        "{}",
        stderr(&o)
    );
    let r = report_of(&e, &id);
    assert_eq!(r["approvals"][0]["method"], "none_required");
    assert_eq!(r["approvals"][0]["binding"], "checked");
    assert_eq!(r["approvals"][2]["phase"], "succeeded");
}

#[test]
fn a_second_submission_returns_the_recorded_outcome_and_merges_nothing_again() {
    let e = env();
    let (id, head) = waiting_task(&e);
    let first = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(first.status.code(), Some(0), "{}", json_of(&first));
    let tip = git(&e.repo, &["rev-parse", "HEAD"]);
    let before = report_of(&e, &id);
    let second = e.igris(&[
        "merge",
        &id,
        "--approved",
        &format!("--expect-commit={head}"),
    ]);
    assert_eq!(
        second.status.code(),
        Some(0),
        "{} {}",
        json_of(&second),
        stderr(&second)
    );
    let v = json_of(&second);
    assert_eq!(
        (v["status"].as_str(), v["already_merged"].as_bool()),
        (Some("merged"), Some(true))
    );
    assert_eq!(v["commit"], json_of(&first)["commit"]);
    assert_eq!(
        git(&e.repo, &["rev-parse", "HEAD"]),
        tip,
        "nothing merged again"
    );
    assert_eq!(
        report_of(&e, &id),
        before,
        "the second submission wrote nothing"
    );
}

#[test]
fn a_merge_that_fails_records_the_failure_and_the_next_yes_is_a_new_approval() {
    let e = env();
    let (id, head) = waiting_task(&e);
    // The base moves on, so the task branch cannot fast-forward onto it.
    fs::write(e.repo.join("other.txt"), "x").unwrap();
    git(&e.repo, &["add", "."]);
    git(&e.repo, &["commit", "-q", "-m", "base moved"]);
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    let r = report_of(&e, &id);
    assert_eq!(
        r["status"], "needs_approval",
        "a failed merge is not a merged task"
    );
    let recs = r["approvals"].as_array().unwrap();
    assert_eq!(recs.len(), 3, "{recs:?}");
    assert_eq!(recs[2]["phase"], "failed");
    assert!(
        recs[2]["note"]
            .as_str()
            .unwrap()
            .contains("cannot fast-forward"),
        "{recs:?}"
    );
    // A failed approval is used up: trying again needs a yes again, recorded as another approval.
    let again = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(again.status.code(), Some(1), "{}", json_of(&again));
    let recs = report_of(&e, &id)["approvals"].as_array().unwrap().clone();
    assert_eq!(recs.len(), 6, "{recs:?}");
    assert_ne!(recs[0]["id"], recs[3]["id"]);
    assert_eq!(recs[3]["commit"], head.as_str());
}

#[test]
fn a_report_that_has_records_but_not_ones_igris_could_have_written_is_refused() {
    let e = env();
    let (id, _) = waiting_task(&e);
    edit_report(&e, &id, |r| {
        r["approvals"] =
            json!([{"entry": "transition", "approval": "ghost", "phase": "succeeded", "at": 5}]);
    });
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    assert!(
        json_of(&o)["error"]
            .as_str()
            .unwrap()
            .contains("approval records"),
        "{}",
        json_of(&o)
    );
    assert!(!e.repo.join("a.txt").exists());
}

#[test]
fn a_second_submission_for_another_commit_is_refused_and_still_prints_the_approved_line() {
    let e = env();
    let (id, head) = waiting_task(&e);
    assert_eq!(
        e.igris(&["merge", &id, "--approved"]).status.code(),
        Some(0)
    );
    let other = "0".repeat(40);
    let o = e.igris(&[
        "merge",
        &id,
        "--approved",
        &format!("--expect-commit={other}"),
    ]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    let err = json_of(&o)["error"].as_str().unwrap().to_string();
    assert!(
        err.contains(&head[..8]) && err.contains("00000000"),
        "{err}"
    );
    assert!(
        stderr(&o).contains("does not identify the approver"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn a_commit_that_is_already_on_the_base_is_not_claimed_or_called_merged() {
    let e = env();
    let (id, head) = waiting_task(&e);
    // Someone landed it by hand: the base already holds the task's commit.
    git(&e.repo, &["merge", "--ff-only", &head]);
    let before = report_of(&e, &id);
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    assert!(
        json_of(&o)["error"].as_str().unwrap().contains("already"),
        "{}",
        json_of(&o)
    );
    assert_eq!(report_of(&e, &id), before, "nothing was recorded");
}

// ---- M2 slice 4 (#268): a rewound base is refused ----

#[test]
fn a_base_that_was_rewound_since_the_task_started_is_refused() {
    let e = env();
    e.fake.on("worktree-remove", "worktree-remove.json");
    let before = git(&e.repo, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    // A commit the task starts from, then the owner takes it back off the base.
    fs::write(e.repo.join("reverted.txt"), "x").unwrap();
    git(&e.repo, &["add", "."]);
    git(
        &e.repo,
        &["commit", "-q", "-m", "a change the owner later removes"],
    );
    let id = finished_task(&e);
    // The task started (and was classified) on this tip; `finished_task` edits a held report, so
    // the tip a real start records is set here.
    let started = git(&e.repo, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    edit_report(&e, &id, |r| r["base_sha"] = json!(started));
    git(&e.repo, &["reset", "-q", "--hard", &before]);
    let wt = e.repo.parent().unwrap().join("wt");
    git(
        &e.repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    let o = e.igris(&["merge", &id]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    let err = json_of(&o)["error"].as_str().unwrap().to_string();
    assert!(
        err.contains("moved backwards") && err.contains("main"),
        "{err}"
    );
    assert!(
        !e.repo.join("a.txt").exists() && !e.repo.join("reverted.txt").exists(),
        "nothing landed"
    );
    assert!(
        report_of(&e, &id).get("approvals").is_none_or(|a| a
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["entry"] != "transition")),
        "nothing was claimed"
    );
    assert_eq!(
        git(&e.repo, &["rev-parse", "refs/heads/main"]).trim(),
        before
    );
}

#[test]
fn a_report_from_before_the_base_was_recorded_still_merges() {
    let e = env();
    e.fake.on("worktree-remove", "worktree-remove.json");
    let id = finished_task(&e);
    edit_report(&e, &id, |r| {
        r.as_object_mut().unwrap().remove("base_sha");
    });
    let wt = e.repo.parent().unwrap().join("wt");
    git(
        &e.repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
    let o = e.igris(&["merge", &id]);
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
}

// ---- M2 slice 5: a claim with no outcome is reconciled, and never repeated on a guess ----

/// What a crash after the claim leaves: an approval and a claim made at `at`, no outcome.
fn crashed_claim(e: &Env, id: &str, head: &str, old_tip: &str, at: u64) {
    edit_report(e, id, |r| {
        r["approvals"] = json!([
            {"entry": "approval", "id": "land-1", "kind": "land", "task": id, "repo": "x",
             "ref": "refs/heads/main", "base": old_tip, "commit": head, "subject": "x",
             "method": "flag", "binding": "checked", "issued_at": at.saturating_sub(1), "expires_at": at + 3599},
            {"entry": "transition", "approval": "land-1", "phase": "claimed", "at": at,
             "intent": {"target_ref": "refs/heads/main", "expected_old_tip": old_tip, "intended_new_tip": head}}
        ]);
    });
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[test]
fn a_claim_whose_ref_never_moved_is_settled_as_failed_and_a_new_yes_merges() {
    let e = env();
    let (id, head) = waiting_task(&e);
    let old = git(&e.repo, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    crashed_claim(&e, &id, &head, &old, 2);
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
    assert!(e.repo.join("a.txt").exists());
    let recs = report_of(&e, &id)["approvals"].as_array().unwrap().clone();
    assert_eq!(recs.len(), 6, "{recs:?}");
    assert_eq!(recs[2]["phase"], "failed");
    assert!(
        recs[2]["note"].as_str().unwrap().contains("never moved"),
        "{recs:?}"
    );
    assert_eq!(
        (recs[3]["id"].as_str(), recs[5]["phase"].as_str()),
        (Some("land-2"), Some("succeeded"))
    );
}

#[test]
fn a_claim_whose_ref_reached_the_intended_commit_is_settled_as_merged_and_not_repeated() {
    let e = env();
    let (id, head) = waiting_task(&e);
    let old = git(&e.repo, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    // Crashed after the ref moved and after the cleanup deleted the branch, before the outcome.
    git(&e.repo, &["merge", "--ff-only", &head]);
    git(&e.repo, &["branch", "-D", &format!("igris/{id}")]);
    crashed_claim(&e, &id, &head, &old, 2);
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(0), "{} {}", json_of(&o), stderr(&o));
    let v = json_of(&o);
    assert_eq!(
        (
            v["status"].as_str(),
            v["already_merged"].as_bool(),
            v["reconciled"].as_bool()
        ),
        (Some("merged"), Some(true), Some(true))
    );
    let r = report_of(&e, &id);
    assert_eq!(r["status"], "merged");
    let recs = r["approvals"].as_array().unwrap();
    assert_eq!(recs.len(), 3, "no new approval: {recs:?}");
    assert_eq!(recs[2]["phase"], "succeeded");
    assert_eq!(git(&e.repo, &["rev-parse", "refs/heads/main"]).trim(), head);
}

#[test]
fn a_claim_whose_ref_is_somewhere_else_is_unknown_and_stays_for_a_person() {
    let e = env();
    let (id, head) = waiting_task(&e);
    let old = git(&e.repo, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    // The base moved to something that is neither the old tip nor the task's commit.
    fs::write(e.repo.join("other.txt"), "x").unwrap();
    git(&e.repo, &["add", "."]);
    git(&e.repo, &["commit", "-q", "-m", "an unrelated change"]);
    crashed_claim(&e, &id, &head, &old, 2);
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    let err = json_of(&o)["error"].as_str().unwrap().to_string();
    assert!(
        err.contains("did not finish") && err.contains("git log"),
        "{err}"
    );
    assert!(!e.repo.join("a.txt").exists(), "nothing merged on a guess");
    let recs = report_of(&e, &id)["approvals"].as_array().unwrap().clone();
    assert_eq!(
        (recs.len(), recs[2]["phase"].as_str()),
        (3, Some("unknown")),
        "{recs:?}"
    );
    // Asking again changes nothing.
    let again = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(again.status.code(), Some(1));
    assert_eq!(report_of(&e, &id)["approvals"].as_array().unwrap().len(), 3);
}

#[test]
fn a_claim_made_minutes_ago_is_left_alone_it_may_still_be_running() {
    let e = env();
    let (id, head) = waiting_task(&e);
    let old = git(&e.repo, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    crashed_claim(&e, &id, &head, &old, unix_now() - 300);
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    assert!(
        json_of(&o)["error"]
            .as_str()
            .unwrap()
            .contains("less than ten minutes"),
        "{}",
        json_of(&o)
    );
    assert_eq!(
        report_of(&e, &id)["approvals"].as_array().unwrap().len(),
        2,
        "nothing was written"
    );
    assert!(!e.repo.join("a.txt").exists());
}

#[test]
fn a_merge_the_reflog_shows_but_that_was_rewound_is_unknown_not_failed() {
    let e = env();
    let (id, head) = waiting_task(&e);
    let old = git(&e.repo, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    // The merge happened, then someone took the base back to where it was.
    git(&e.repo, &["merge", "--ff-only", &head]);
    git(&e.repo, &["reset", "-q", "--hard", &old]);
    crashed_claim(&e, &id, &head, &old, 2);
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    assert!(
        !e.repo.join("a.txt").exists(),
        "not merged again on a guess"
    );
    let recs = report_of(&e, &id)["approvals"].as_array().unwrap().clone();
    assert_eq!(recs[2]["phase"], "unknown", "{recs:?}");
    assert!(
        recs[2]["note"].as_str().unwrap().contains("not there now"),
        "{recs:?}"
    );
}

#[test]
fn without_a_reflog_nothing_can_be_proved_and_a_person_looks() {
    let e = env();
    let (id, head) = waiting_task(&e);
    let old = git(&e.repo, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    git(&e.repo, &["config", "core.logAllRefUpdates", "false"]);
    fs::remove_dir_all(e.repo.join(".git/logs")).unwrap();
    git(&e.repo, &["merge", "--ff-only", &head]);
    crashed_claim(&e, &id, &head, &old, 2);
    let o = e.igris(&["merge", &id, "--approved"]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    let recs = report_of(&e, &id)["approvals"].as_array().unwrap().clone();
    assert_eq!(recs[2]["phase"], "unknown", "{recs:?}");
    assert!(
        recs[2]["note"].as_str().unwrap().contains("not readable"),
        "{recs:?}"
    );
}

#[test]
fn a_reconciled_merge_is_refused_for_another_expected_commit() {
    let e = env();
    let (id, head) = waiting_task(&e);
    let old = git(&e.repo, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    git(&e.repo, &["merge", "--ff-only", &head]);
    crashed_claim(&e, &id, &head, &old, 2);
    let other = "1".repeat(40);
    let o = e.igris(&[
        "merge",
        &id,
        "--approved",
        &format!("--expect-commit={other}"),
    ]);
    assert_eq!(o.status.code(), Some(1), "{}", json_of(&o));
    assert!(
        json_of(&o)["error"]
            .as_str()
            .unwrap()
            .contains("expected commit"),
        "{}",
        json_of(&o)
    );
}
