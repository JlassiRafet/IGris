//! Background installs, live checks and key stores run with a timeout while the app stays usable.
//! Every command has fixed argv. Only a key store gets stdin, and its output is discarded. Quitting
//! or closing the terminal kills running jobs and their child processes, except merges.
use crate::activity::{Activity, Entry};
use crate::clean::last_lines;
use crate::tui::detect_worker::Msg;
use igris_core::secret::Secret;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Output kept per job: only the tail is ever read, but the pipes must be drained to the end so
/// the command never blocks on a full pipe.
const KEEP: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct JobId(pub u32);

#[derive(Clone, Debug, PartialEq)]
pub struct JobEnd {
    /// The exit code; `None` when it did not start or was killed.
    pub code: Option<i32>,
    /// The last 20 output lines, clean of escape sequences.
    pub tail: Vec<String>,
    pub timed_out: bool,
    /// False when the program could not be started at all.
    pub started: bool,
}

/// Arguments owned by a pipeline job, supplied by its parent.
#[allow(dead_code)]
pub struct TaskJob {
    pub exe: PathBuf,
    pub task: String,
    pub repo: PathBuf,
    pub run_id: String,
    /// The owner said yes to starting this exact text (`igris run --approved`). Only Home's
    /// start-approve confirm sets it.
    pub approved: bool,
    /// The `--config` the held task was first run with, so the approved run uses the same agents,
    /// checks and policy that the box was shown for.
    pub config: Option<PathBuf>,
}

/// The arguments of `igris run`. `approved` adds `--approved`: the task text is one argument, never
/// split or run through a shell.
pub(crate) fn task_args(
    task: &str,
    repo: &std::path::Path,
    run_id: &str,
    approved: bool,
    config: Option<&std::path::Path>,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec!["run".into()];
    if approved {
        args.push("--approved".into());
        // Home's box was answered: say so, so the report records it.
        args.push("--approval-method=home_confirmation".into());
    }
    args.extend([
        format!("--task={task}").into(),
        "--repo".into(),
        repo.into(),
        format!("--run-id={run_id}").into(),
    ]);
    if let Some(config) = config {
        args.push("--config".into());
        args.push(config.into());
    }
    args
}

#[derive(Default)]
struct Slot {
    child: Mutex<Option<Child>>,
    /// Cancellation also prevents a queued job from starting.
    cancelled: AtomicBool,
    done: AtomicBool,
    started: AtomicBool,
    task: bool,
    merge: bool,
    interruption: Option<PathBuf>,
}

fn absolute_home() -> std::io::Result<PathBuf> {
    let home = igris_core::decide::igris_home();
    if home.is_absolute() {
        Ok(home)
    } else {
        Ok(std::env::current_dir()?.join(home))
    }
}

fn mark_interrupted(path: &std::path::Path) {
    if let (Some(parent), Ok(now)) = (
        path.parent(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH),
    ) {
        let _ = igris_core::private::create_dir_all(parent).and_then(|()| {
            igris_core::private::file_options()
                .write(true)
                .truncate(true)
                .open(path)?
                .write_all(now.as_secs().to_string().as_bytes())
        });
    }
}

/// The running jobs. Dropping the set stops jobs other than merges.
#[derive(Default)]
pub struct JobSet {
    slots: Vec<(JobId, Arc<Slot>)>,
}

impl JobSet {
    /// Run `argv` in the background. The result arrives as `Msg::Job(id, ..)`; the command and how
    /// it ended are added to `log`. After `timeout` the command and everything it started is killed.
    pub fn spawn(
        &mut self,
        tx: Sender<Msg>,
        id: JobId,
        argv: &'static [&'static str],
        timeout: Duration,
        log: Arc<Mutex<Activity>>,
    ) {
        self.spawn_job(tx, id, argv, timeout, log, None);
    }

    /// Hand a key to the fixed store command on stdin without capturing either output stream.
    pub fn spawn_store(
        &mut self,
        tx: Sender<Msg>,
        id: JobId,
        argv: &'static [&'static str],
        timeout: Duration,
        log: Arc<Mutex<Activity>>,
        key: Secret,
    ) {
        self.spawn_job(tx, id, argv, timeout, log, Some(key));
    }

    fn spawn_job(
        &mut self,
        tx: Sender<Msg>,
        id: JobId,
        argv: &'static [&'static str],
        timeout: Duration,
        log: Arc<Mutex<Activity>>,
        key: Option<Secret>,
    ) {
        self.slots.retain(|(_, s)| !s.done.load(Ordering::SeqCst));
        let slot = Arc::new(Slot::default());
        self.slots.push((id, slot.clone()));
        std::thread::spawn(move || {
            let started = Instant::now();
            let Some((program, args)) = argv.split_first() else {
                let _ = tx.send(Msg::Job(
                    id,
                    failed_to_start("could not start: no command".into()),
                ));
                slot.done.store(true, Ordering::SeqCst);
                return;
            };
            let mut cmd = Command::new(igris_core::platform::program_here(program));
            cmd.args(args);
            let end = run(cmd, Some(timeout), &slot, key, |timed_out| {
                let _ = tx.send(Msg::StoreWaiting(timed_out));
            });
            slot.done.store(true, Ordering::SeqCst);
            if let Ok(mut log) = log.lock() {
                log.push(Entry {
                    argv: argv.iter().map(|a| (*a).to_string()).collect(),
                    code: end.code,
                    secs: started.elapsed().as_secs_f32(),
                });
            }
            let _ = tx.send(Msg::Job(id, end));
        });
    }

    /// Start one pipeline task using an explicit executable and owned arguments.
    #[allow(dead_code)] // Consumed by the Home integration in the next slice.
    pub fn spawn_task(
        &mut self,
        tx: Sender<Msg>,
        id: JobId,
        job: TaskJob,
        log: Arc<Mutex<Activity>>,
    ) {
        let TaskJob {
            exe,
            task,
            repo,
            run_id,
            approved,
            config,
        } = job;
        let home = absolute_home();
        self.slots.retain(|(_, s)| !s.done.load(Ordering::SeqCst));
        let slot = Arc::new(Slot {
            task: true,
            interruption: home
                .as_ref()
                .ok()
                .filter(|_| igris_core::orchestrate::valid_id(&run_id))
                .map(|home| home.join("runs").join(&run_id).join("interrupted")),
            ..Slot::default()
        });
        self.slots.push((id, slot.clone()));
        std::thread::spawn(move || {
            let started = Instant::now();
            let end = if let Err(e) = &home {
                failed_to_start(format!("could not resolve IGRIS_HOME: {e}"))
            } else if task.contains('\0') {
                failed_to_start("task contains a NUL byte".into())
            } else {
                let mut cmd = Command::new(exe);
                cmd.env("IGRIS_HOME", home.unwrap()).args(task_args(
                    &task,
                    &repo,
                    &run_id,
                    approved,
                    config.as_deref(),
                ));
                run(cmd, None, &slot, None, |_| {})
            };
            slot.done.store(true, Ordering::SeqCst);
            if let Ok(mut log) = log.lock() {
                log.push(Entry {
                    argv: vec!["igris".into(), "run".into()],
                    code: end.code,
                    secs: started.elapsed().as_secs_f32(),
                });
            }
            let _ = tx.send(Msg::Job(id, end));
        });
    }

    pub fn spawn_merge(
        &mut self,
        tx: Sender<Msg>,
        id: JobId,
        exe: PathBuf,
        repo: PathBuf,
        task_id: String,
        sha: String,
    ) {
        let home = absolute_home();
        self.slots.retain(|(_, s)| !s.done.load(Ordering::SeqCst));
        let slot = Arc::new(Slot {
            merge: true,
            ..Slot::default()
        });
        self.slots.push((id, slot.clone()));
        std::thread::spawn(move || {
            let end = if let Err(e) = &home {
                failed_to_start(format!("could not resolve IGRIS_HOME: {e}"))
            } else if !igris_core::orchestrate::valid_id(&task_id)
                || sha.len() != 40
                || !sha.bytes().all(|c| c.is_ascii_hexdigit())
            {
                failed_to_start("Invalid task ID or commit.".into())
            } else {
                let mut cmd = Command::new(exe);
                cmd.env("IGRIS_HOME", home.unwrap())
                    .current_dir(repo)
                    .arg("merge")
                    .arg("--approved")
                    .arg("--approval-method=home_confirmation")
                    .arg(format!("--expect-commit={sha}"))
                    .arg("--")
                    .arg(task_id);
                run(cmd, None, &slot, None, |_| {})
            };
            slot.done.store(true, Ordering::SeqCst);
            let _ = tx.send(Msg::Job(id, end));
        });
    }

    /// Ask the worker to stop this job without waiting on the UI thread.
    pub fn cancel(&self, id: JobId) {
        for (_, slot) in self.slots.iter().filter(|(job, _)| *job == id) {
            slot.cancelled.store(true, Ordering::SeqCst);
        }
    }

    pub fn merge_running(&self) -> bool {
        self.slots
            .iter()
            .any(|(_, slot)| slot.merge && !slot.done.load(Ordering::SeqCst))
    }

    /// Kill running non-merge jobs and what they started.
    pub fn kill_all(&mut self) -> bool {
        let mut stopped_task = false;
        for (_, slot) in &self.slots {
            if slot.merge {
                let deadline = Instant::now() + Duration::from_secs(2);
                while !slot.started.load(Ordering::SeqCst)
                    && !slot.done.load(Ordering::SeqCst)
                    && Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                continue;
            }
            let mut child = slot.child.lock().unwrap_or_else(PoisonError::into_inner);
            slot.cancelled.store(true, Ordering::SeqCst);
            if let Some(c) = child.as_mut() {
                if !matches!(c.try_wait(), Ok(Some(_))) {
                    kill_tree(c);
                    if slot.task && c.wait().is_ok() {
                        stopped_task = true;
                        if let Some(path) = &slot.interruption {
                            mark_interrupted(path);
                        }
                    }
                }
            } else if slot.task
                && !slot.started.load(Ordering::SeqCst)
                && !slot.done.load(Ordering::SeqCst)
            {
                if let Some(path) = &slot.interruption {
                    mark_interrupted(path);
                }
                stopped_task = true;
            }
        }
        stopped_task
    }
}

impl Drop for JobSet {
    fn drop(&mut self) {
        let _ = self.kill_all();
    }
}

fn failed_to_start(what: String) -> JobEnd {
    JobEnd {
        code: None,
        tail: vec![what],
        timed_out: false,
        started: false,
    }
}

#[cfg(all(test, unix))]
pub(crate) fn spawn_test_script(
    jobs: &mut JobSet,
    id: JobId,
    job: TaskJob,
    script: &str,
    log: Arc<Mutex<Activity>>,
) -> mpsc::Receiver<Msg> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(&job.exe, script).unwrap();
    std::fs::set_permissions(&job.exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    for attempt in 0..50 {
        let (tx, rx) = mpsc::channel();
        jobs.spawn_task(
            tx,
            id,
            TaskJob {
                exe: job.exe.clone(),
                task: job.task.clone(),
                repo: job.repo.clone(),
                run_id: job.run_id.clone(),
                approved: job.approved,
                config: job.config.clone(),
            },
            log.clone(),
        );
        let slot = jobs.slots.last().unwrap().1.clone();
        while !slot.started.load(Ordering::SeqCst) && !slot.done.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        if slot.started.load(Ordering::SeqCst) {
            return rx;
        }
        let result = rx.recv().unwrap();
        match result {
            Msg::Job(_, end) if end.tail.join(" ").contains("Text file busy") && attempt < 49 => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => panic!("task script failed to start: {other:?}"),
        }
    }
    unreachable!()
}

fn run(
    mut cmd: Command,
    timeout: Option<Duration>,
    slot: &Slot,
    key: Option<Secret>,
    waiting: impl FnOnce(bool),
) -> JobEnd {
    let is_store = key.is_some();
    let program = cmd.get_program().to_string_lossy().into_owned();
    if key.is_some() {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    } else {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
    }
    #[cfg(unix)]
    {
        // Its own process group, so a kill reaches everything the command starts.
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let (stdin, stdout, stderr) = {
        // Register the child before shutdown can return, and never start one after shutdown.
        let mut held = slot.child.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.cancelled.load(Ordering::SeqCst) {
            return failed_to_start("cancelled before starting".into());
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return failed_to_start(format!("could not start {program}: {e}")),
        };
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        *held = Some(child);
        slot.started.store(true, Ordering::SeqCst);
        pipes
    };
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    if let (Some(mut stdin), Some(key)) = (stdin, key) {
        // A large paste can fill the pipe if the child never reads. Keep supervising while the
        // writer waits. Killing the reader closes the pipe and the writer drops the key.
        std::thread::spawn(move || {
            let _ = stdin
                .write_all(key.expose().as_bytes())
                .and_then(|()| stdin.write_all(b"\n"));
        });
    }
    let output = Arc::new(Mutex::new(Vec::<u8>::new()));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let mut readers = 0;
    if let Some(out) = stdout {
        read_into(out, output.clone(), done_tx.clone());
        readers += 1;
    }
    if let Some(err) = stderr {
        read_into(err, output.clone(), done_tx.clone());
        readers += 1;
    }
    drop(done_tx);
    let (code, timed_out) = loop {
        {
            let mut held = slot.child.lock().unwrap_or_else(PoisonError::into_inner);
            let child = held.as_mut().expect("the job registered its child");
            let status = child.try_wait();
            if let Ok(Some(status)) = status {
                *held = None;
                break (status.code(), false);
            }
            let timed_out = deadline.is_some_and(|deadline| Instant::now() >= deadline);
            if slot.cancelled.load(Ordering::SeqCst) || timed_out || status.is_err() {
                kill_tree(child);
                if is_store {
                    drop(held);
                    wait_for_store_exit(
                        || {
                            let mut held =
                                slot.child.lock().unwrap_or_else(PoisonError::into_inner);
                            if held
                                .as_mut()
                                .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))))
                            {
                                *held = None;
                                true
                            } else {
                                false
                            }
                        },
                        Duration::from_secs(2),
                        || waiting(timed_out),
                    );
                } else {
                    let mut child = held.take().expect("the job registered its child");
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                }
                break (None, timed_out);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // A background process of the command may keep the pipes open: wait a moment, then read
    // what there is.
    for _ in 0..readers {
        if done_rx.recv_timeout(Duration::from_millis(300)).is_err() {
            break;
        }
    }
    let bytes = output
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    JobEnd {
        code,
        tail: last_lines(&String::from_utf8_lossy(&bytes), 20),
        timed_out,
        started: true,
    }
}

// Keep the store slot occupied until exit is observed, while reporting a prolonged stop.
fn wait_for_store_exit(mut exited: impl FnMut() -> bool, limit: Duration, waiting: impl FnOnce()) {
    let deadline = Instant::now() + limit;
    let mut waiting = Some(waiting);
    loop {
        if exited() {
            return;
        }
        if Instant::now() >= deadline
            && let Some(report) = waiting.take()
        {
            report();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Read a pipe to its end on its own thread, keeping the last `KEEP` bytes in `into`.
fn read_into(mut pipe: impl Read + Send + 'static, into: Arc<Mutex<Vec<u8>>>, done: Sender<()>) {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let mut kept = into.lock().unwrap_or_else(PoisonError::into_inner);
            kept.extend_from_slice(&chunk[..n]);
            if kept.len() > 2 * KEEP {
                let cut = kept.len() - KEEP;
                kept.drain(..cut);
            }
        }
        let _ = done.send(());
    });
}

/// Kill the command and everything it started.
fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        // A negative pid names the process group the command leads.
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        // taskkill /T is best effort; detached descendants or a missing taskkill can escape it.
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill(); // the command itself, if the group kill could not run
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[cfg(unix)]
    #[test]
    fn shutdown_marker_follows_last_report_write() {
        use std::os::unix::fs::PermissionsExt;
        if std::env::var_os("IGRIS_ORDER_TEST_CHILD").is_none() {
            let dir = igris_core::testdir::make("marker-order");
            let kill = dir.join("kill");
            std::fs::write(&kill, "#!/bin/sh\n/bin/sleep 0.3\nexec /bin/kill \"$@\"\n").unwrap();
            std::fs::set_permissions(&kill, std::fs::Permissions::from_mode(0o755)).unwrap();
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "job::tests::shutdown_marker_follows_last_report_write",
                ])
                .env("IGRIS_ORDER_TEST_CHILD", &dir)
                .env("PATH", &dir)
                .status()
                .unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(status.success());
            return;
        }
        let dir = PathBuf::from(std::env::var_os("IGRIS_ORDER_TEST_CHILD").unwrap());
        let report = dir.join("report");
        let marker = dir.join("run/interrupted");
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "while :; do printf report > \"$1\"; done", "task"])
            .arg(&report);
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        let child = cmd.spawn().unwrap();
        let slot = Arc::new(Slot {
            child: Mutex::new(Some(child)),
            task: true,
            interruption: Some(marker.clone()),
            ..Slot::default()
        });
        let mut jobs = JobSet {
            slots: vec![(JobId(1), slot)],
        };
        while !report.exists() {
            std::thread::yield_now();
        }
        jobs.kill_all();
        let marker_time = std::fs::metadata(marker).unwrap().modified().unwrap();
        let report_time = std::fs::metadata(report).unwrap().modified().unwrap();
        assert!(
            marker_time >= report_time,
            "marker precedes final report write"
        );
    }

    #[cfg(unix)]
    #[test]
    fn interruption_marker_is_private_with_umask_022() {
        use std::os::unix::fs::PermissionsExt;
        if std::env::var_os("IGRIS_MODE_TEST_CHILD").is_none() {
            let dir = igris_core::testdir::make("marker-mode");
            let status = Command::new("/bin/sh")
                .args(["-c", "umask 022; exec \"$@\"", "test"])
                .arg(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "job::tests::interruption_marker_is_private_with_umask_022",
                ])
                .env("IGRIS_MODE_TEST_CHILD", &dir)
                .status()
                .unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(status.success());
            return;
        }
        let dir = PathBuf::from(std::env::var_os("IGRIS_MODE_TEST_CHILD").unwrap()).join("runs/id");
        let marker = dir.join("interrupted");
        mark_interrupted(&marker);
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&marker).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_marker_and_absolute_child_home() {
        if std::env::var_os("IGRIS_MARKER_TEST_CHILD").is_none() {
            let dir = igris_core::testdir::make("marker-child");
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "job::tests::shutdown_marker_and_absolute_child_home",
                    "--nocapture",
                ])
                .current_dir(&dir)
                .env("IGRIS_HOME", "relative-home")
                .env("IGRIS_MARKER_TEST_CHILD", "1")
                .status()
                .unwrap();
            assert!(status.success());
            std::fs::remove_dir_all(dir).unwrap();
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::current_dir().unwrap();
        let exe = dir.join("fake");
        std::fs::write(
            &exe,
            "#!/bin/sh\nprintf '%s\\n' \"$IGRIS_HOME\"\nexec sleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut jobs = JobSet::default();
        let rx = spawn_test_script(
            &mut jobs,
            JobId(7),
            TaskJob {
                exe: exe.clone(),
                task: "test".into(),
                repo: dir.clone(),
                run_id: "task-id".into(),
                approved: false,
                config: None,
            },
            "#!/bin/sh\nprintf '%s\\n' \"$IGRIS_HOME\"\nexec sleep 30\n",
            Arc::new(Mutex::new(Activity::default())),
        );
        std::thread::sleep(Duration::from_millis(100));
        jobs.kill_all();
        let end = finished(&rx);
        assert_eq!(end.tail, [dir.join("relative-home").to_str().unwrap()]);
        let marker = dir.join("relative-home/runs/task-id/interrupted");
        assert!(
            std::fs::read_to_string(marker)
                .unwrap()
                .parse::<u64>()
                .is_ok()
        );
        std::fs::write(&exe, "#!/bin/sh\nprintf '%s\\n' \"$IGRIS_HOME\"\n").unwrap();
        let (tx, rx) = mpsc::channel();
        jobs.spawn_merge(
            tx,
            JobId(8),
            exe,
            dir.clone(),
            "merge-id".into(),
            "a".repeat(40),
        );
        let Msg::Job(_, end) = rx.recv_timeout(Duration::from_secs(10)).unwrap() else {
            panic!()
        };
        assert_eq!(end.tail, [dir.join("relative-home").to_str().unwrap()]);
        jobs.kill_all();
        assert!(!dir.join("relative-home/runs/merge-id/interrupted").exists());
    }

    #[cfg(unix)]
    #[test]
    fn merge_job_passes_fixed_arguments_to_executable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = igris_core::testdir::make("merge-argv");
        let exe = dir.join("fake");
        std::fs::write(&exe, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let mut jobs = JobSet::default();
        for attempt in 0..50 {
            let (tx, rx) = mpsc::channel();
            jobs.spawn_merge(
                tx,
                JobId(0x80000000),
                exe.clone(),
                dir.clone(),
                "-x1".into(),
                sha.into(),
            );
            let Msg::Job(_, end) = rx.recv().unwrap() else {
                panic!("unexpected message")
            };
            if !end.started && end.tail.join(" ").contains("Text file busy") && attempt < 49 {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            assert_eq!(end.code, Some(0), "{:?}", end.tail);
            assert_eq!(
                end.tail,
                vec![
                    "merge",
                    "--approved",
                    "--approval-method=home_confirmation",
                    &format!("--expect-commit={sha}"),
                    "--",
                    "-x1"
                ]
            );
            use clap::Parser;
            let cli = crate::Cli::try_parse_from(
                std::iter::once("igris".to_owned()).chain(end.tail.clone()),
            )
            .unwrap();
            assert!(
                matches!(cli.cmd, Some(crate::Cmd::Merge { id, approved: true, expect_commit: Some(commit), approval_method: Some(m), .. }) if id == "-x1" && commit == sha && m == "home_confirmation")
            );
            break;
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_leaves_merge_running() {
        use std::os::unix::fs::PermissionsExt;
        let dir = igris_core::testdir::make("merge-shutdown");
        let exe = dir.join("fake");
        std::fs::write(&exe, "#!/bin/sh\ntouch marker\nexec sleep 30\n").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (tx, _rx) = mpsc::channel();
        let mut jobs = JobSet::default();
        jobs.spawn_merge(tx, JobId(1), exe, dir.clone(), "id".into(), "a".repeat(40));
        let slot = jobs.slots.last().unwrap().1.clone();
        jobs.kill_all();
        let started_at_shutdown = slot.started.load(Ordering::SeqCst);
        for _ in 0..200 {
            if dir.join("marker").exists() || slot.done.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let marker = dir.join("marker").exists();
        let mut child = slot.child.lock().unwrap();
        let alive = child.as_mut().is_some_and(|child| {
            let alive = child.try_wait().unwrap().is_none();
            kill_tree(child);
            alive
        });
        drop(child);
        std::fs::remove_dir_all(dir).unwrap();
        assert!(
            started_at_shutdown,
            "shutdown returned before merge started"
        );
        assert!(marker, "merge did not create its marker");
        assert!(alive, "merge was killed during shutdown");
    }

    #[cfg(unix)]
    #[test]
    fn task_script_retries_a_busy_executable() {
        let dir = igris_core::testdir::make("task-script-busy");
        let exe = dir.join("fake");
        let file = std::fs::File::create(&exe).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(file);
        });
        let mut jobs = JobSet::default();
        let rx = spawn_test_script(
            &mut jobs,
            JobId(7),
            TaskJob {
                exe,
                task: "task".into(),
                repo: dir,
                run_id: "id".into(),
                approved: false,
                config: None,
            },
            "#!/bin/sh\nexit 0\n",
            Arc::new(Mutex::new(Activity::default())),
        );
        assert_eq!(finished(&rx).code, Some(0));
        release.join().unwrap();
    }

    // The commands below need `sh`, so they and their tests are Unix-only.
    #[cfg(unix)]
    const LINES: &[&str] = &[
        "sh",
        "-c",
        "i=1; while [ $i -le 30 ]; do echo line$i; i=$((i+1)); done; exit 3",
    ];
    #[cfg(unix)]
    const SLEEPS: &[&str] = &["sh", "-c", "sleep 30"];
    #[cfg(unix)]
    const ESCAPES: &[&str] = &[
        "sh",
        "-c",
        "printf 'a\\033[31mred\\033[0m \\033]52;c;aGk=\\007done\\n'",
    ];
    #[cfg(unix)]
    const READS_STDIN: &[&str] = &["sh", "-c", "cat; echo done"];
    const MISSING: &[&str] = &["igris-no-such-tool-for-tests"];
    /// A shell that starts a grandchild and records its pid.
    #[cfg(unix)]
    const GRANDCHILD_A: &[&str] = &[
        "sh",
        "-c",
        "sleep 60 & echo $! > /tmp/igris-job-test-a.pid; wait",
    ];
    #[cfg(unix)]
    const GRANDCHILD_B: &[&str] = &[
        "sh",
        "-c",
        "sleep 60 & echo $! > /tmp/igris-job-test-b.pid; wait",
    ];

    fn start(
        argv: &'static [&'static str],
        timeout_ms: u64,
    ) -> (JobSet, mpsc::Receiver<Msg>, Arc<Mutex<Activity>>) {
        let (tx, rx) = mpsc::channel();
        let log = Arc::new(Mutex::new(Activity::default()));
        let mut jobs = JobSet::default();
        jobs.spawn(
            tx,
            JobId(7),
            argv,
            Duration::from_millis(timeout_ms),
            log.clone(),
        );
        (jobs, rx, log)
    }

    fn finished(rx: &mpsc::Receiver<Msg>) -> JobEnd {
        match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(Msg::Job(id, end)) => {
                assert_eq!(id, JobId(7));
                end
            }
            other => panic!("no job result: {other:?}"),
        }
    }

    fn run(argv: &'static [&'static str], timeout_ms: u64) -> (JobEnd, Arc<Mutex<Activity>>) {
        let (_jobs, rx, log) = start(argv, timeout_ms);
        (finished(&rx), log)
    }

    #[cfg(unix)]
    fn alive(pid: u32) -> bool {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output();
        out.is_ok_and(|o| {
            let stat = String::from_utf8_lossy(&o.stdout).trim().to_string();
            o.status.success() && !stat.is_empty() && !stat.starts_with('Z')
        })
    }

    #[cfg(unix)]
    fn pid_from(path: &str) -> u32 {
        for _ in 0..150 {
            if let Some(pid) = std::fs::read_to_string(path)
                .ok()
                .and_then(|t| t.trim().parse().ok())
            {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("{path} never appeared");
    }

    #[cfg(unix)]
    fn gone_soon(pid: u32) -> bool {
        (0..150).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            !alive(pid)
        })
    }

    #[cfg(unix)]
    #[test]
    fn task_arguments_are_exact_and_nul_is_rejected() {
        let dir = igris_core::testdir::make("task-argv");
        let exe = dir.join("fake");
        let output = dir.join("args");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\0' \"$@\" > '{}'\n",
            output.display()
        );
        for task in ["; rm -rf x", "$(x)", "first\nsecond", "a\x1b[31mb"] {
            let log = Arc::new(Mutex::new(Activity::default()));
            let mut jobs = JobSet::default();
            let rx = spawn_test_script(
                &mut jobs,
                JobId(7),
                TaskJob {
                    exe: exe.clone(),
                    task: task.into(),
                    repo: dir.clone(),
                    run_id: "run-1".into(),
                    approved: false,
                    config: None,
                },
                &script,
                log.clone(),
            );
            assert_eq!(finished(&rx).code, Some(0));
            let bytes = std::fs::read(&output).unwrap();
            let args: Vec<_> = bytes.split(|b| *b == 0).collect();
            assert_eq!(
                args,
                [
                    b"run".as_slice(),
                    format!("--task={task}").as_bytes(),
                    b"--repo",
                    dir.as_os_str().as_encoded_bytes(),
                    b"--run-id=run-1",
                    b""
                ]
            );
            assert!(!format!("{:?}", log.lock().unwrap().entries()).contains(task));
        }
        // An approved start adds `--approved` before the task, and the task is still one argument.
        let log = Arc::new(Mutex::new(Activity::default()));
        let mut jobs = JobSet::default();
        let rx = spawn_test_script(
            &mut jobs,
            JobId(7),
            TaskJob {
                exe: exe.clone(),
                task: "--approved; rm -rf x".into(),
                repo: dir.clone(),
                run_id: "run-2".into(),
                approved: true,
                config: Some(dir.join("team.toml")),
            },
            &script,
            log,
        );
        assert_eq!(finished(&rx).code, Some(0));
        let bytes = std::fs::read(&output).unwrap();
        let args: Vec<_> = bytes.split(|b| *b == 0).collect();
        assert_eq!(
            args,
            [
                b"run".as_slice(),
                b"--approved",
                b"--approval-method=home_confirmation",
                b"--task=--approved; rm -rf x",
                b"--repo",
                dir.as_os_str().as_encoded_bytes(),
                b"--run-id=run-2",
                b"--config",
                dir.join("team.toml").as_os_str().as_encoded_bytes(),
                b""
            ]
        );
        let (tx, rx) = mpsc::channel();
        let mut jobs = JobSet::default();
        jobs.spawn_task(
            tx,
            JobId(7),
            TaskJob {
                exe,
                task: "bad\0text".into(),
                repo: dir,
                run_id: "id".into(),
                approved: false,
                config: None,
            },
            Arc::new(Mutex::new(Activity::default())),
        );
        let end = finished(&rx);
        assert!(!end.started && end.tail.join(" ").contains("NUL"));
    }

    #[cfg(unix)]
    #[test]
    fn a_job_reports_the_exit_code_and_the_last_20_lines() {
        let (end, _) = run(LINES, 20_000);
        assert_eq!(end.code, Some(3));
        assert!(end.started && !end.timed_out);
        assert_eq!(end.tail.len(), 20);
        assert_eq!(
            (end.tail[0].as_str(), end.tail[19].as_str()),
            ("line11", "line30")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_job_past_its_timeout_is_killed_and_flagged() {
        let began = Instant::now();
        let (end, _) = run(SLEEPS, 300);
        assert!(end.timed_out && end.started);
        assert_eq!(end.code, None);
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "it waited for the sleep"
        );
    }

    #[cfg(unix)]
    #[test]
    fn key_store_deadline_also_covers_a_blocked_stdin_writer() {
        let (tx, rx) = mpsc::channel();
        let mut jobs = JobSet::default();
        jobs.spawn_store(
            tx,
            JobId(7),
            SLEEPS,
            Duration::from_millis(500),
            Arc::new(Mutex::new(Activity::default())),
            Secret::new("x".repeat(1024 * 1024)),
        );
        let end = finished(&rx);
        assert!(end.started && end.timed_out);
        assert!(end.code.is_none() && end.tail.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_a_running_key_store_kills_the_child() {
        let (tx, rx) = mpsc::channel();
        let mut jobs = JobSet::default();
        jobs.spawn_store(
            tx,
            JobId(7),
            SLEEPS,
            Duration::from_secs(60),
            Arc::new(Mutex::new(Activity::default())),
            Secret::new("test-input".into()),
        );
        let slot = &jobs.slots[0].1;
        let pid = (0..150)
            .find_map(|_| {
                let pid = slot.child.lock().unwrap().as_ref().map(Child::id);
                if pid.is_none() {
                    std::thread::sleep(Duration::from_millis(20));
                }
                pid
            })
            .expect("the store started");
        jobs.cancel(JobId(7));
        let end = finished(&rx);
        assert!(end.started && !end.timed_out && end.code.is_none());
        assert!(gone_soon(pid), "the store child is still running");
    }

    #[cfg(unix)]
    #[test]
    fn kill_all_ends_running_children_and_what_they_started() {
        let path = "/tmp/igris-job-test-a.pid";
        let _ = std::fs::remove_file(path);
        let (mut jobs, rx, _) = start(GRANDCHILD_A, 60_000);
        let pid = pid_from(path);
        assert!(alive(pid));
        jobs.kill_all();
        let _ = finished(&rx);
        assert!(gone_soon(pid), "the grandchild {pid} is still running");
        let _ = std::fs::remove_file(path);
    }

    #[cfg(unix)]
    #[test]
    fn dropping_the_job_set_kills_the_children_too() {
        let path = "/tmp/igris-job-test-b.pid";
        let _ = std::fs::remove_file(path);
        let (jobs, _rx, _) = start(GRANDCHILD_B, 60_000);
        let pid = pid_from(path);
        assert!(alive(pid));
        drop(jobs);
        assert!(gone_soon(pid), "the grandchild {pid} is still running");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_late_store_exit_keeps_the_slot_busy_and_reports_why() {
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let (exit_tx, exit_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            // A fake child remains alive until the test allows it to exit.
            wait_for_store_exit(
                || exit_rx.try_recv().is_ok(),
                Duration::from_millis(50),
                || waiting_tx.send(()).unwrap(),
            );
            done_tx.send(()).unwrap();
        });
        waiting_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            done_rx.try_recv().is_err(),
            "the slot was released before exit"
        );
        exit_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn a_command_that_cannot_start_reports_started_false() {
        let (end, _) = run(MISSING, 5_000);
        assert!(!end.started);
        assert_eq!(end.code, None);
        assert!(end.tail[0].starts_with("could not start igris-no-such-tool-for-tests"));
    }

    #[cfg(unix)]
    #[test]
    fn escape_sequences_in_output_are_stripped_from_the_tail() {
        let (end, _) = run(ESCAPES, 5_000);
        assert_eq!(end.tail, ["ared done"]);
    }

    #[cfg(unix)]
    #[test]
    fn stdin_is_closed_so_a_tool_that_reads_it_does_not_wait() {
        let (end, _) = run(READS_STDIN, 5_000);
        assert_eq!(end.tail, ["done"]);
        assert!(!end.timed_out);
    }

    #[cfg(unix)]
    #[test]
    fn every_job_adds_an_activity_entry() {
        let (_, log) = run(LINES, 20_000);
        let log = log.lock().unwrap();
        assert_eq!(log.entries().len(), 1);
        assert_eq!(log.entries()[0].argv[0], "sh");
        assert_eq!(log.entries()[0].code, Some(3));
    }
}
