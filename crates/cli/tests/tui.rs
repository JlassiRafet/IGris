//! The real `igris` binary in a pseudo-terminal (portable-pty), its screen read with vt100: what
//! TestBackend can't see (the event loop, keys, terminal setup and restore, exit codes).

mod common;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, SlavePty, native_pty_system};

const ROWS: u16 = 24;
const COLS: u16 = 80;

struct Pty {
    env: common::Env,
    master: Box<dyn MasterPty + Send>,
    slave: Box<dyn SlavePty + Send>,
    /// Shared with the reader thread, which answers the terminal's queries.
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    /// The screen, and every byte the terminal received.
    out: Arc<Mutex<(vt100::Parser, Vec<u8>)>>,
    child: Box<dyn Child + Send + Sync>,
}

impl Pty {
    fn open(extra: &[(&str, &str)]) -> Pty {
        // Not the controlling terminal: on macOS, when a session leader with one exits, the
        // terminal is revoked and the later `stty` can't use it (EBADF). crossterm reads stdin.
        Pty::start("", extra, (ROWS, COLS), false)
    }

    /// `ctty`: make the PTY igris's controlling terminal, which a resize (SIGWINCH) needs.
    fn start(recording: &str, extra: &[(&str, &str)], size: (u16, u16), ctty: bool) -> Pty {
        Pty::start_as(recording, extra, size, ctty, false)
    }

    /// `kitty`: the terminal says it has the kitty keyboard protocol, as kitty does.
    fn start_as(
        recording: &str,
        extra: &[(&str, &str)],
        (rows, cols): (u16, u16),
        ctty: bool,
        kitty: bool,
    ) -> Pty {
        let env = common::env(recording);
        let pair = native_pty_system().openpty(size(rows, cols)).unwrap();
        let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_igris"));
        cmd.set_controlling_tty(ctty);
        cmd.cwd(&env.repo);
        cmd.env("XDG_DATA_HOME", env.dir.path().join("data"));
        cmd.env("XDG_RUNTIME_DIR", env.dir.path().join("run"));
        cmd.env("TERM", "xterm-256color");
        cmd.env("IGRIS_FAKE_RECORDING", env.dir.path().join("rec.jsonl"));
        cmd.env_remove("IGRIS_TEST_PANIC");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let child = pair.slave.spawn_command(cmd).unwrap();
        let out = Arc::new(Mutex::new((
            vt100::Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), 0),
            Vec::new(),
        )));
        let mut reader = pair.master.try_clone_reader().unwrap();
        let sink = out.clone();
        let writer = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
        let replies = writer.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let mut answered = 0;
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                let mut o = sink.lock().unwrap();
                o.0.process(&buf[..n]);
                o.1.extend_from_slice(&buf[..n]);
                // A real terminal answers the device-attributes query (and kitty the keyboard
                // flags query before it); vt100 doesn't, so this does.
                let asked = count(&o.1, b"\x1b[c");
                drop(o);
                while answered < asked {
                    answered += 1;
                    let reply: &[u8] = if kitty {
                        b"\x1b[?0u\x1b[?62c"
                    } else {
                        b"\x1b[?62c"
                    };
                    let mut w = replies.lock().unwrap();
                    let _ = w.write_all(reply).and_then(|()| w.flush());
                }
            }
        });
        Pty {
            env,
            master: pair.master,
            slave: pair.slave,
            writer,
            out,
            child,
        }
    }

    fn resize(&self, rows: u16, cols: u16) {
        // The screen model first, so the redraw that follows lands on the new size.
        self.out
            .lock()
            .unwrap()
            .0
            .set_size(rows.try_into().unwrap(), cols.try_into().unwrap());
        self.master.resize(size(rows, cols)).unwrap();
    }

    fn screen(&self) -> String {
        self.out.lock().unwrap().0.screen().contents()
    }

    fn wait_for(&self, text: &str) {
        let t = Instant::now();
        while !self.screen().contains(text) {
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "no {text:?} on the screen:\n{}",
                self.screen()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn keys(&mut self, bytes: &[u8]) {
        let mut w = self.writer.lock().unwrap();
        w.write_all(bytes).unwrap();
        w.flush().unwrap();
    }

    /// How many times igris wrote `seq` to the terminal.
    fn sent(&self, seq: &[u8]) -> usize {
        count(&self.out.lock().unwrap().1, seq)
    }

    fn exit_code(&mut self) -> u32 {
        let t = Instant::now();
        loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                return s.exit_code();
            }
            assert!(t.elapsed() < Duration::from_secs(10), "igris didn't exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn signal(&self, name: &str) {
        let pid = self.child.process_id().unwrap().to_string();
        let ok = std::process::Command::new("kill")
            .args([name, &pid])
            .status()
            .unwrap();
        assert!(ok.success());
    }

    /// After igris exits: the screen is back to normal, and `stty -a`, run in the same terminal,
    /// shows the line settings back on.
    fn assert_restored(&self) {
        let mut stty = CommandBuilder::new("stty");
        stty.arg("-a");
        stty.set_controlling_tty(false);
        let mut c = self.slave.spawn_command(stty).unwrap();
        assert!(c.wait().unwrap().success());
        // stty writes after igris, so once its output is here, all of igris's is too.
        let t = Instant::now();
        let flags = loop {
            let raw = String::from_utf8_lossy(&self.out.lock().unwrap().1).into_owned();
            let words: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
            if words.iter().any(|w| w.ends_with("icanon")) {
                break words;
            }
            assert!(t.elapsed() < Duration::from_secs(10), "no stty output");
            std::thread::sleep(Duration::from_millis(20));
        };
        for f in ["isig", "icanon"] {
            assert!(flags.iter().any(|w| w == f), "{f} is off: {flags:?}");
            assert!(!flags.iter().any(|w| *w == format!("-{f}")), "{f} is off");
        }
        assert_eq!(
            self.sent(b"\x1b[>1u"),
            self.sent(b"\x1b[<1u"),
            "kitty keyboard flags pushed and not popped"
        );
        let o = self.out.lock().unwrap();
        let s = o.0.screen();
        assert!(!s.alternate_screen(), "still on the alternate screen");
        assert!(!s.hide_cursor(), "the cursor is still hidden");
        assert!(!s.bracketed_paste(), "bracketed paste is still on");
        assert_eq!(
            s.mouse_protocol_mode(),
            vt100::MouseProtocolMode::None,
            "mouse reporting is still on"
        );
    }

    fn core_answers(&self) -> bool {
        UnixStream::connect(self.env.socket()).is_ok()
    }
}

fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

fn size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        self.env.shutdown();
    }
}

#[test]
fn keys_then_ctrl_c_twice_quits_restores_and_leaves_the_core_running() {
    let mut p = Pty::open(&[]);
    p.wait_for("ctrl+c twice to quit");
    assert!(p.core_answers(), "igris didn't start the core");
    p.keys(b"fix it");
    p.wait_for("\u{258e} fix it");
    // Ctrl+Z is a key in raw mode: the text stays and the hint says why nothing happened.
    p.keys(b"\x1a");
    p.wait_for("suspend comes in a later version");
    assert!(p.screen().contains("\u{258e} fix it"));
    // Ctrl+C with text clears it; then twice on the empty input quits.
    p.keys(b"\x03");
    p.wait_for("ctrl+c twice to quit");
    assert!(!p.screen().contains("fix it"));
    p.keys(b"\x03");
    p.wait_for("Press Ctrl+C again to quit.");
    p.keys(b"\x03");
    // Even idle, it asks: Quit leaves the core running.
    p.wait_for("[x] Quit and stop the core");
    p.keys(b"q\r");
    assert_eq!(p.exit_code(), 0);
    p.assert_restored();
    assert!(p.core_answers(), "quitting stopped the core");
}

/// An idle screen can stop the core without pkill.
#[test]
fn an_idle_screen_stops_the_core_from_the_quit_dialog() {
    let mut p = Pty::open(&[]);
    p.wait_for("ctrl+c twice to quit");
    assert!(p.core_answers());
    p.keys(b"\x03\x03");
    p.wait_for("Nothing is running.");
    p.keys(b"x\r");
    assert_eq!(p.exit_code(), 0);
    p.assert_restored();
    let t = Instant::now();
    while p.core_answers() || p.env.socket().exists() {
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "the core is still running"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_panic_restores_the_terminal_and_prints_its_message() {
    let mut p = Pty::open(&[("IGRIS_TEST_PANIC", "1")]);
    assert_eq!(p.exit_code(), 101);
    p.assert_restored();
    p.wait_for("IGRIS_TEST_PANIC is set");
}

/// kitty sends Shift+Enter as Enter unless asked for its keyboard protocol; igris asks only a
/// terminal that says it has it, and gives the terminal back as it found it.
#[test]
fn a_kitty_terminal_gets_shift_enter_as_a_new_line_and_its_keys_back() {
    let mut p = Pty::start_as("", &[], (ROWS, COLS), false, true);
    p.wait_for("ctrl+c twice to quit");
    assert_eq!(p.sent(b"\x1b[>1u"), 1, "keyboard flags not asked for");
    p.keys(b"first");
    p.keys(b"\x1b[13;2u");
    p.keys(b"second");
    p.wait_for("\u{258e} second");
    assert!(p.screen().contains("\u{258e} first"), "{}", p.screen());
    assert!(!p.screen().contains("Tasks"), "Shift+Enter sent the task");
    p.keys(b"\x03");
    p.wait_for("Describe a task");
    p.keys(b"\x03\x03");
    p.wait_for("[x] Quit and stop the core");
    p.keys(b"q\r");
    assert_eq!(p.exit_code(), 0);
    p.assert_restored();
    assert_eq!(p.sent(b"\x1b[<1u"), 1);
}

#[test]
fn a_terminal_without_the_kitty_protocol_is_never_sent_it() {
    let mut p = Pty::open(&[]);
    p.wait_for("ctrl+c twice to quit");
    p.keys(b"\x03\x03");
    p.wait_for("[x] Quit and stop the core");
    p.keys(b"q\r");
    assert_eq!(p.exit_code(), 0);
    p.assert_restored();
    assert_eq!((p.sent(b"\x1b[>1u"), p.sent(b"\x1b[<1u")), (0, 0));
}

#[test]
fn a_panic_or_a_signal_gives_kitty_its_keys_back() {
    let mut p = Pty::start_as("", &[("IGRIS_TEST_PANIC", "1")], (ROWS, COLS), false, true);
    assert_eq!(p.exit_code(), 101);
    p.assert_restored();
    assert_eq!(p.sent(b"\x1b[>1u"), 1);
    let mut p = Pty::start_as("", &[], (ROWS, COLS), false, true);
    p.wait_for("ctrl+c twice to quit");
    p.signal("-TERM");
    assert_eq!(p.exit_code(), 143);
    p.assert_restored();
    assert_eq!(p.sent(b"\x1b[>1u"), 1);
}

#[test]
fn sigterm_sighup_and_sigint_restore_the_terminal() {
    for (name, code) in [("-TERM", 143), ("-HUP", 129), ("-INT", 130)] {
        let mut p = Pty::open(&[]);
        p.wait_for("ctrl+c twice to quit");
        p.signal(name);
        assert_eq!(p.exit_code(), code, "{name}");
        p.assert_restored();
        assert!(p.core_answers(), "{name} stopped the core");
    }
}

#[test]
fn without_a_terminal_bare_igris_says_so_and_other_commands_work() {
    let env = common::env("");
    let out = env.igris().output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("IGris's screen needs a terminal."), "{err}");
    assert!(!env.socket().exists(), "the core started for nothing");
    let help = env.igris().arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: igris"));
}

/// The TUI replaced `igris run` and `igris export`; clap now refuses both.
#[test]
fn run_and_export_are_gone() {
    let env = common::env("");
    for args in [&["run", "x"][..], &["export", "t-1"]] {
        let out = env.igris().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains(&format!("unrecognized subcommand '{}'", args[0])),
            "{err}"
        );
    }
    assert!(!env.socket().exists(), "the core started for nothing");
}

/// Ctrl+C twice while a task runs asks first; Quit leaves the task running in the core.
#[test]
fn quitting_with_a_task_running_leaves_it_running_in_the_core() {
    let rec =
        "{\"event\": {\"type\": \"text\", \"delta\": \"working\\n\"}}\n{\"sleep_ms\": 30000}\n";
    let mut p = Pty::start(rec, &[], (40, 120), false);
    p.wait_for("ctrl+c twice to quit");
    p.keys(b"keep going\r");
    p.wait_for("working");
    p.keys(b"\x03\x03");
    p.wait_for("1 task keeps running in the core.");
    assert!(
        !p.screen().contains("Quit and stop the core"),
        "{}",
        p.screen()
    );
    p.keys(b"q\r");
    assert_eq!(p.exit_code(), 0);
    p.assert_restored();
    let tasks = p.env.tasks();
    assert_eq!(tasks.len(), 1, "{tasks:?}");
    assert_eq!(tasks[0].1, "running", "{tasks:?}");
}

/// With nothing running, "Quit and stop the core" stops it.
#[test]
fn quit_and_stop_the_core_stops_it() {
    let rec = r#"{"write": {"path": "out.txt", "content": "done\n"}}
"#;
    let mut p = Pty::start(rec, &[], (40, 120), false);
    p.wait_for("ctrl+c twice to quit");
    p.keys(b"edit\r");
    p.wait_for("ready to land");
    p.keys(b"\x03\x03");
    p.wait_for("[x] Quit and stop the core");
    p.keys(b"x\r");
    assert_eq!(p.exit_code(), 0);
    p.assert_restored();
    let t = Instant::now();
    while p.core_answers() || p.env.socket().exists() {
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "the core is still running"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The log's `line NN` rows on the screen, in order.
fn log_lines(screen: &str) -> Vec<u32> {
    screen
        .lines()
        .filter_map(|l| l.split("line ").nth(1))
        .filter_map(|n| n.get(..2)?.parse().ok())
        .collect()
}

#[test]
fn resizing_while_the_log_streams_loses_and_doubles_no_line() {
    let mut rec = String::new();
    for i in 1..=40 {
        rec += &format!("{{\"event\": {{\"type\": \"text\", \"delta\": \"line {i:02}\\n\"}}}}\n");
        rec += "{\"sleep_ms\": 60}\n";
    }
    rec += "{\"event\": {\"type\": \"turn_ended\", \"outcome\": {\"type\": \"completed\"}}}\n";
    let mut p = Pty::start(&rec, &[], (40, 120), true);
    p.wait_for("ctrl+c twice to quit");
    p.keys(b"stream the lines\r");
    p.wait_for("stream-the-lines-");
    // Alt+2: the task's tab.
    p.keys(b"\x1b2");
    p.wait_for("Message this task");
    for (rows, cols) in [(24, 80), (40, 120), (24, 80), (40, 120)] {
        std::thread::sleep(Duration::from_millis(300));
        p.resize(rows, cols);
    }
    p.wait_for("line 40");
    std::thread::sleep(Duration::from_millis(300));
    let lines = log_lines(&p.screen());
    let want: Vec<u32> = (41 - lines.len() as u32..=40).collect();
    assert!(lines.len() > 20, "{}", p.screen());
    assert_eq!(lines, want, "lost or doubled lines:\n{}", p.screen());
    p.resize(24, 80);
    std::thread::sleep(Duration::from_millis(300));
    let lines = log_lines(&p.screen());
    let want: Vec<u32> = (41 - lines.len() as u32..=40).collect();
    assert!(lines.len() > 5, "{}", p.screen());
    assert_eq!(lines, want, "after the last resize:\n{}", p.screen());
}

/// Cards in the real screen: a permission answered with Ctrl+N, a letter and Enter; then the
/// land card lands the very merge commit it showed.
#[test]
fn a_permission_and_the_land_are_answered_from_their_cards() {
    let rec = r#"{"event": {"type": "permission", "id": "p1", "kind": "edit", "command": null, "paths": ["notes.txt"], "cwd": ".", "network_hosts": [], "raw": {}}}
{"write": {"path": "notes.txt", "content": "approved\n"}}
"#;
    let mut p = Pty::start(rec, &[], (40, 120), false);
    p.wait_for("ctrl+c twice to quit");
    p.keys(b"note please\r");
    p.wait_for("wants to edit files");
    // A letter typed in the input never answers: it stays text.
    p.keys(b"a");
    p.wait_for("\u{258e} a");
    p.keys(b"\x7f\x0e");
    p.wait_for("esc back to the input");
    p.keys(b"a");
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        p.screen().contains("wants to edit files"),
        "a letter only picks"
    );
    p.keys(b"\r");
    p.wait_for("ready to land");
    // The task status and its actionable card arrive independently.
    p.wait_for("Proposed merge, not landed yet: ");
    let screen = p.screen();
    let merge = screen
        .lines()
        .find_map(|l| l.split("Proposed merge, not landed yet: ").nth(1))
        .and_then(|r| r.split_whitespace().next())
        .unwrap_or_else(|| panic!("no merge id:\n{screen}"))
        .to_owned();
    p.keys(b"\x0e");
    p.wait_for("[l] Land");
    p.keys(b"l\r");
    // The card closes once the land is done ("not landed yet" is on the card itself).
    let t = Instant::now();
    while p.screen().contains("ready to land") || !p.screen().contains("landed") {
        assert!(t.elapsed() < Duration::from_secs(10), "{}", p.screen());
        std::thread::sleep(Duration::from_millis(20));
    }
    let repo = &p.env.repo;
    assert_eq!(
        common::git(repo, &["rev-parse", &merge]),
        common::git(repo, &["rev-parse", "HEAD"]),
        "the land card's merge is what landed"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("notes.txt")).unwrap(),
        "approved\n"
    );
}

/// A command longer than the screen: its actions stay visible, its end can be reached, its log
/// opens over it, and only a pick and Enter answer it.
#[test]
fn a_long_permission_command_is_reviewed_and_denied_in_a_small_terminal() {
    let command = format!("echo {}THE-END", "x ".repeat(1500));
    let rec = format!(
        r#"{{"event": {{"type": "text", "delta": "about to ask\n"}}}}
{{"event": {{"type": "permission", "id": "p1", "kind": "execute", "command": "{command}", "paths": [], "cwd": ".", "network_hosts": [], "raw": {{}}}}}}
"#
    );
    let mut p = Pty::start(&rec, &[], (ROWS, COLS), false);
    p.wait_for("ctrl+c twice to quit");
    p.keys(b"run it\r");
    p.wait_for("[c] Cancel task");
    assert!(!p.screen().contains("THE-END"), "{}", p.screen());
    // Ctrl+N focuses the card; End shows the last line.
    p.keys(b"\x0e");
    p.wait_for("tab: log");
    p.keys(b"\x1b[F");
    p.wait_for("THE-END");
    assert!(p.screen().contains("[a] Allow once"), "{}", p.screen());
    p.keys(b"\t");
    p.wait_for("about to ask");
    p.keys(b"\x1b");
    p.wait_for("wants to run a command");
    p.keys(b"d\r");
    let t = Instant::now();
    while p.screen().contains("wants to run a command") {
        assert!(t.elapsed() < Duration::from_secs(10), "{}", p.screen());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// crossterm's default reader stops after the first 1,024 bytes of a burst until another key is
/// pressed (crossterm #1142): the end of a long text, and the Enter after it, went missing.
#[test]
fn a_long_paste_and_the_enter_after_it_arrive_without_another_key() {
    let mut p = Pty::open(&[]);
    p.wait_for("ctrl+c twice to quit");
    let paste = format!("\x1b[200~fix {}THE-END\x1b[201~", "the bug ".repeat(400));
    p.keys(paste.as_bytes());
    p.wait_for("THE-END");
    p.keys(b"\x03and then ");
    p.keys(format!("{}\r", "typed fast ".repeat(200)).as_bytes());
    // The task's title, cut for the list: the text itself has no "…".
    p.wait_for("and then typed fast typ…");
}
