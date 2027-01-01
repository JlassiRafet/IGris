//! IGris's terminal screens: an Elm loop over one model. Input and signals become messages on
//! one channel; `update` changes the model and returns commands; `view` draws it.

mod app;
mod cards;
mod diff;
mod link;
mod log;
mod pane;
mod term;
mod view;
mod wordmark;

use std::io;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use crossterm::event::{Event, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

pub use app::Exit;
use app::{Cmd, Model, Msg, update};
pub use link::proto_mismatch;
use view::view;

/// Runs the screens until the user quits or a signal arrives; the terminal is restored on
/// every way out, a panic included. `version` is shown in the header.
pub fn run(version: &'static str) -> io::Result<Exit> {
    let (tx, rx) = channel();
    // Before the terminal changes, so a signal can't end the program with it still raw.
    signals(tx.clone())?;
    term::install_panic_hook();
    let mut real = term::Real(io::stdout());
    term::setup(&mut real)?;
    let res = run_loop(version, tx, &rx);
    term::restore(&mut real);
    res
}

fn run_loop(version: &'static str, tx: Sender<Msg>, rx: &Receiver<Msg>) -> io::Result<Exit> {
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let core = link::start(tx.clone());
    // Checking the machine runs `claude --version`: off the loop, so the screen never waits.
    let offers = tx.clone();
    std::thread::spawn(move || drop(offers.send(Msg::Offers(igris_core::agent_offers()))));
    std::thread::spawn(move || {
        loop {
            // A quiet second becomes a tick, so elapsed times move.
            let msg = match crossterm::event::poll(Duration::from_secs(1)) {
                Ok(true) => crossterm::event::read().map_or(Msg::InputLost, Msg::Term),
                Ok(false) => Msg::Tick(Instant::now()),
                Err(_) => Msg::InputLost,
            };
            let lost = matches!(msg, Msg::InputLost);
            if tx.send(msg).is_err() || lost {
                return;
            }
        }
    });
    let repo = std::env::current_dir()?;
    let mut m = Model::new(version, repo, igris_core::runs_where, Instant::now());
    m.size = crossterm::terminal::size()?;
    terminal.draw(|f| view(&m, f))?;
    // A test hook for the restore-after-panic check; release builds don't have it.
    #[cfg(debug_assertions)]
    if std::env::var_os("IGRIS_TEST_PANIC").is_some() {
        panic!("IGRIS_TEST_PANIC is set");
    }
    loop {
        // The signal thread holds a sender for the life of the program, so this never ends.
        let Ok(msg) = rx.recv() else {
            return Ok(Exit::InputLost);
        };
        // Moving the pointer changes nothing; a scroll or a click must show at once.
        let redraw = !matches!(
            &msg,
            Msg::Term(Event::Mouse(e))
                if matches!(e.kind, MouseEventKind::Moved | MouseEventKind::Drag(_))
        );
        match update(&mut m, msg) {
            Some(Cmd::Exit(e)) => return Ok(e),
            // If the link is gone, it has said so with `CoreGone`.
            Some(Cmd::Send(req)) => drop(core.send(req)),
            None => {}
        }
        if redraw {
            terminal.draw(|f| view(&m, f))?;
        }
    }
}

/// SIGTERM, SIGHUP (a closed SSH session) and SIGINT each become one message.
fn signals(tx: Sender<Msg>) -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()?;
    let (mut term, mut hup, mut int) = {
        let _in = rt.enter();
        (
            signal(SignalKind::terminate())?,
            signal(SignalKind::hangup())?,
            signal(SignalKind::interrupt())?,
        )
    };
    std::thread::spawn(move || {
        rt.block_on(async move {
            let n = tokio::select! {
                _ = term.recv() => 15,
                _ = hup.recv() => 1,
                _ = int.recv() => 2,
            };
            let _ = tx.send(Msg::Signal(n));
            // Keep the sender alive, so the loop's channel never closes under it.
            std::future::pending::<()>().await;
        });
    });
    Ok(())
}
