//! Every agent and check runs in its own process group. Stopping sends SIGINT, then SIGTERM,
//! then SIGKILL to the whole group, and returns only once no process of the group is left.

use std::io;
use std::process::ExitStatus;
use std::time::Duration;

use igris_contracts::StopReason;
use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep, timeout};

/// How long SIGKILL may take before `stop` reports processes it could not end.
const KILL_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);

pub struct Group {
    child: Child,
    pgid: Pid,
    grace: Duration,
    ended: bool,
}

impl Group {
    /// Starts `cmd` as the leader of a new process group. `grace` is how long each of SIGINT
    /// and SIGTERM gets before the next signal.
    pub fn spawn(mut cmd: Command, grace: Duration) -> io::Result<Group> {
        let child = cmd.process_group(0).kill_on_drop(true).spawn()?;
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("child exited before its id was read"))?;
        let pid = i32::try_from(pid).map_err(io::Error::other)?;
        Ok(Group {
            child,
            pgid: Pid::from_raw(pid),
            grace,
            ended: false,
        })
    }

    /// The leader, for its pipes. Wait through [`Group::wait`] or [`Group::stop`], not on the
    /// child directly: they know when the group id is free.
    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Waits for the leader, at most `limit`. Either way the whole group is gone on return:
    /// processes the leader left behind are stopped too.
    pub async fn wait(&mut self, limit: Duration) -> io::Result<Result<ExitStatus, StopReason>> {
        match timeout(limit, self.child.wait()).await {
            Ok(status) => {
                let status = status?;
                self.stop().await?;
                Ok(Ok(status))
            }
            Err(_) => {
                self.stop().await?;
                Ok(Err(StopReason::TimeLimit))
            }
        }
    }

    /// Ends the whole group and returns the leader's exit status.
    pub async fn stop(&mut self) -> io::Result<ExitStatus> {
        if !self.ended {
            self.end_group().await?;
            self.ended = true;
        }
        self.child.wait().await
    }

    async fn end_group(&mut self) -> io::Result<()> {
        for sig in [Signal::SIGINT, Signal::SIGTERM] {
            if !self.signal(sig)? || self.gone_within(self.grace).await? {
                return Ok(());
            }
        }
        self.signal(Signal::SIGKILL)?;
        match self.gone_within(KILL_WAIT).await? {
            true => Ok(()),
            false => Err(io::Error::other("processes still alive after SIGKILL")),
        }
    }

    /// False when the group is already empty.
    fn signal(&self, sig: Signal) -> io::Result<bool> {
        match killpg(self.pgid, sig) {
            Ok(()) => Ok(true),
            Err(Errno::ESRCH) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Polls until no process is left in the group, reaping the leader on the way so its
    /// zombie doesn't count. After this returns true the group id may be reused, so nothing
    /// is sent to it again.
    async fn gone_within(&mut self, within: Duration) -> io::Result<bool> {
        let deadline = Instant::now() + within;
        loop {
            self.child.try_wait()?;
            match killpg(self.pgid, None) {
                Err(Errno::ESRCH) => return Ok(true),
                Ok(()) | Err(Errno::EPERM) => {}
                Err(e) => return Err(e.into()),
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            sleep(POLL).await;
        }
    }
}

/// Ends process groups this process didn't start: SIGTERM, then SIGKILL to what is left after
/// `grace`. Blocking.
pub fn end_groups(pgids: &[i32], grace: Duration) {
    // 0 and 1 would be our own group and everything there is.
    let left = || {
        let groups = pgids.iter().filter(|p| **p > 1).map(|p| Pid::from_raw(*p));
        groups.filter(|p| killpg(*p, None) != Err(Errno::ESRCH))
    };
    for sig in [Signal::SIGTERM, Signal::SIGKILL] {
        for group in left() {
            let _ = killpg(group, sig);
        }
        let deadline = Instant::now() + grace;
        while left().next().is_some() && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
    }
}

impl Drop for Group {
    /// Best effort for a group nobody stopped: SIGKILL to all of it, not just the leader.
    fn drop(&mut self) {
        if !self.ended {
            let _ = killpg(self.pgid, Signal::SIGKILL);
        }
    }
}
