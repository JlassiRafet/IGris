//! A throwaway repo, IGris folders and a fake recording per test, and the `igris` binary
//! pointed at them.

// Each test binary uses part of these helpers.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub struct Env {
    pub dir: tempfile::TempDir,
    pub repo: PathBuf,
    pub base: String,
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// `recording` is the fake agent's JSONL.
pub fn env(recording: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README"), "x\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
    let base = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(dir.path().join("rec.jsonl"), recording).unwrap();
    Env { dir, repo, base }
}

impl Env {
    pub fn igris(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_igris"));
        c.env("XDG_DATA_HOME", self.dir.path().join("data"))
            .env("XDG_RUNTIME_DIR", self.dir.path().join("run"))
            .env("IGRIS_FAKE_RECORDING", self.dir.path().join("rec.jsonl"))
            .env_remove("NO_COLOR");
        c
    }

    /// Every task's `(id, state)`, from the core's task list.
    pub fn tasks(&self) -> Vec<(String, String)> {
        let mut s = UnixStream::connect(self.socket()).expect("the core is running");
        let proto = igris_contracts::PROTO;
        s.write_all(
            format!(
                "{{\"id\":1,\"type\":\"hello\",\"proto\":{proto},\"client\":\"test\"}}\n\
                 {{\"id\":2,\"type\":\"list_tasks\"}}\n"
            )
            .as_bytes(),
        )
        .unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut tasks = vec![];
        for line in BufReader::new(s).lines() {
            let line = line.unwrap();
            let v: serde_json::Value = serde_json::from_str(&line).unwrap();
            match v["type"].as_str() {
                Some("task") => tasks.push((
                    v["id"].as_str().unwrap().to_owned(),
                    v["state"].as_str().unwrap().to_owned(),
                )),
                Some("ok") if v["id"] == 2 => break,
                Some("error") => panic!("{line}"),
                _ => {}
            }
        }
        tasks
    }

    pub fn socket(&self) -> PathBuf {
        self.dir.path().join("run/igris/core.sock")
    }

    /// Asks the core to stop and waits until its socket is gone.
    pub fn shutdown(&self) {
        let Ok(mut s) = UnixStream::connect(self.socket()) else {
            return;
        };
        let proto = igris_contracts::PROTO;
        s.write_all(
            format!(
                "{{\"id\":1,\"type\":\"hello\",\"proto\":{proto},\"client\":\"test\"}}\n\
                 {{\"id\":2,\"type\":\"shutdown\",\"keep_tasks\":false}}\n"
            )
            .as_bytes(),
        )
        .unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        for line in BufReader::new(s).lines() {
            if line.map_or(true, |l| l.contains("\"id\":2")) {
                break;
            }
        }
        let t = Instant::now();
        while self.socket().exists() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // A core left running outlives the test and its temp folder.
        if !std::thread::panicking() {
            assert!(!self.socket().exists(), "the core didn't stop");
        }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}
