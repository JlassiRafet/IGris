use std::process::Stdio;
use std::time::{Duration, Instant};

use igris_contracts::StopReason;
use igris_sandbox::process::Group;
use nix::errno::Errno;
use nix::sys::signal::kill;
use nix::unistd::Pid;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

const GRACE: Duration = Duration::from_millis(300);

fn alive(pid: i32) -> bool {
    !matches!(kill(Pid::from_raw(pid), None), Err(Errno::ESRCH))
}

/// Starts `sh -c script`, where the script prints its background `sleep`'s pid first.
async fn sh_with_grandchild(script: &str) -> (Group, i32, i32) {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script).stdout(Stdio::piped());
    let mut g = Group::spawn(cmd, GRACE).unwrap();
    let sh = g.child().id().unwrap() as i32;
    let out = g.child().stdout.take().unwrap();
    let line = BufReader::new(out)
        .lines()
        .next_line()
        .await
        .unwrap()
        .unwrap();
    (g, sh, line.trim().parse().unwrap())
}

#[tokio::test]
async fn stop_ends_the_shell_and_its_grandchild() {
    // A background job of a non-interactive shell ignores SIGINT, so this needs SIGTERM.
    let (mut g, sh, sleep) = sh_with_grandchild("sleep 300 & echo $!; wait").await;
    assert!(alive(sh) && alive(sleep));
    g.stop().await.unwrap();
    assert!(!alive(sh), "sh {sh} still alive");
    assert!(!alive(sleep), "sleep {sleep} still alive");
}

#[tokio::test]
async fn stop_escalates_to_sigkill() {
    let (mut g, sh, sleep) =
        sh_with_grandchild("trap '' INT TERM; sleep 300 & echo $!; wait").await;
    let t = Instant::now();
    g.stop().await.unwrap();
    assert!(t.elapsed() >= GRACE * 2, "SIGKILL came before both graces");
    assert!(!alive(sh) && !alive(sleep));
}

#[tokio::test]
async fn time_limit_returns_time_limit_and_leaves_nothing() {
    let (mut g, sh, sleep) = sh_with_grandchild("sleep 300 & echo $!; wait").await;
    let t = Instant::now();
    assert_eq!(
        g.wait(Duration::from_millis(200)).await.unwrap(),
        Err(StopReason::TimeLimit)
    );
    assert!(t.elapsed() < Duration::from_secs(5));
    assert!(!alive(sh) && !alive(sleep));
}

#[tokio::test]
async fn a_normal_exit_also_ends_what_the_leader_left_behind() {
    let (mut g, _sh, sleep) = sh_with_grandchild("sleep 300 & echo $!; exit 3").await;
    let status = g.wait(Duration::from_secs(10)).await.unwrap().unwrap();
    assert_eq!(status.code(), Some(3));
    assert!(!alive(sleep), "orphaned sleep {sleep} still alive");
}

#[tokio::test]
async fn dropping_a_group_kills_all_of_it() {
    let (g, _sh, sleep) = sh_with_grandchild("sleep 300 & echo $!; wait").await;
    drop(g);
    let t = Instant::now();
    while alive(sleep) && t.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!alive(sleep));
}
