//! IGris's terminal screens: an Elm loop over one model. Input and signals become messages on
//! one channel; `update` changes the model and returns commands; `view` draws it.

mod app;
mod term;

use std::io;
use std::sync::mpsc::{Receiver, Sender, channel};

use crossterm::event::Event;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

pub use app::Exit;
use app::{Cmd, Model, Msg, update, view};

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
    std::thread::spawn(move || {
        loop {
            let msg = crossterm::event::read().map_or(Msg::InputLost, Msg::Term);
            let lost = matches!(msg, Msg::InputLost);
            if tx.send(msg).is_err() || lost {
                return;
            }
        }
    });
    let mut m = Model::new(version);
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
        let redraw = !matches!(msg, Msg::Term(Event::Mouse(_)));
        if let Some(Cmd::Exit(e)) = update(&mut m, msg) {
            return Ok(e);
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
