//! The terminal app: `igris` with no arguments.
//!
//! Keys and mouse clicks both become an `Action`; `state::update` is the only place state changes.

mod action;
mod apply;
mod attached;
mod chain;
mod check;
mod connect;
pub(crate) mod detect_worker;
pub(crate) mod fix;
mod footer;
mod form;
mod header;
mod help;
mod hero;
mod hit;
mod home;
mod input;
mod install;
mod keymap;
mod layout;
mod next_step;
mod palette;
mod pipeline;
mod pipeline_screen;
mod rail;
mod review;
mod sample;
mod state;
mod style;
mod term;
mod test_screen;
mod theme;
mod tools_draw;
mod tools_screen;
mod verify_screen;
mod widgets;
mod wordmark;
mod words;

use action::Action;
use hit::HitMap;
use keymap::{Context, key_to_action};
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, Event, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use state::{Effect, Overlay, Screen, State, type_key, update};
use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use theme::{Env, Theme};

pub const MIN_WIDTH: u16 = 80;
pub const MIN_HEIGHT: u16 = 24;

pub struct Opts {
    pub repo: PathBuf,
    pub no_mouse: bool,
    /// The dashboard instead of the guided setup.
    pub home: bool,
}

pub fn draw(f: &mut Frame, s: &State, t: &Theme, hits: &mut HitMap) {
    hits.clear();
    let area = f.area();
    f.render_widget(Block::new().style(t.backdrop()), area);
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        let msg = format!(
            "Make the window at least {MIN_WIDTH}x{MIN_HEIGHT} (now {}x{})",
            area.width, area.height
        );
        f.render_widget(Paragraph::new(msg).wrap(Wrap { trim: true }), area);
        return;
    }
    if let (Some(c), Some(snap)) = (&s.chain, &s.snapshot) {
        chain::draw::draw_with(f, area, c, snap, t, s.tick, hits);
        if let Some(o) = &s.overlay
            && connect::key_overlay(s)
        {
            draw_overlay(f, area, o, s, t, hits);
            let footer = Rect::new(area.x, area.bottom() - 1, area.width, 1);
            f.render_widget(Block::new().style(t.backdrop()), footer);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("Ctrl-C", t.style(style::Role::Key)),
                    Span::styled(" quit", t.style(style::Role::Dim)),
                ])),
                footer,
            );
        }
        return;
    }
    let big = area.height >= layout::TALL_HEIGHT && t.glyphs == theme::Glyphs::Unicode;
    let a = layout::compute(area, big);
    let clickable = s.overlay.is_none();
    if s.screen == Screen::Check && s.check.view.is_none() {
        // The first scan is running: the brand, centred, with real progress.
        hero::draw(f, area, s, t);
    } else {
        header::draw_band(f, a.band, t, s.tick, big);
        let rule = if t.glyphs == theme::Glyphs::Ascii {
            "-"
        } else {
            "─"
        };
        f.render_widget(
            Paragraph::new(Line::styled(
                rule.repeat(a.rule.width as usize),
                t.style(style::Role::Border),
            )),
            a.rule,
        );
        if let Some(rail) = a.rail {
            rail::draw_rail(f, rail, s, t, hits, clickable);
        }
        if let Some(strip) = a.strip {
            rail::draw_strip(f, strip, s, t, hits, clickable);
        }
        let body = if s.screen == Screen::Home {
            // Home is a card on the black window: Surface under its padding and rows. In truecolor
            // the shade is the edge and there is no frame; below it the frame stays.
            f.render_widget(Block::new().style(t.style(style::Role::Surface)), a.panel);
            let body = home::body(t, a.panel);
            if home::framed(t) {
                f.render_widget(widgets::panel(t, s.screen.title(), clickable), a.panel);
            }
            body
        } else {
            let block = widgets::panel(t, s.screen.title(), clickable);
            let body = block.inner(a.panel);
            f.render_widget(block, a.panel);
            body
        };
        match s.screen {
            Screen::Home => home::draw(f, body, s, t, hits, clickable),
            Screen::Check => check::draw(f, body, s, t, hits, clickable),
            Screen::Tools => tools_draw::draw(f, body, s, t, hits, clickable),
            Screen::Pipeline => pipeline_screen::draw(f, body, s, t, hits, clickable),
            Screen::Verify => verify_screen::draw(f, body, s, t, hits, clickable),
            Screen::Review => review::draw(f, body, s, t, hits, clickable),
            Screen::Test => test_screen::draw(f, body, s, t, hits, clickable),
        }
        let lock_notice = review::lock_notice(s);
        let busy = install::progress_line(s, t.glyphs == theme::Glyphs::Ascii);
        if let Some(msg) = lock_notice.as_ref().or(s.toast.as_ref()).or(busy.as_ref()) {
            let text = widgets::fit(t, msg, a.toast.width as usize);
            f.render_widget(Paragraph::new(text), a.toast);
        }
        if s.screen != Screen::Home {
            draw_next(f, a.next, s, t);
        }
    }
    if let Some(o) = &s.overlay {
        draw_overlay(f, area, o, s, t, hits);
    }
    if s.screen == Screen::Home && s.overlay.is_none() {
        footer::draw_home_footer(
            f,
            a.footer,
            s.home_view.focused,
            s.home_view.approval().is_ok() || s.home_view.start_approval().is_ok(),
            t,
            hits,
        );
    } else {
        footer::draw_footer(f, a.footer, context(s), t, hits);
    }
    // Hover: tint the item under the pointer, but never a backdrop or an inert area.
    let hovered = s
        .hover
        .and_then(|(x, y)| hits.rect_at(x, y))
        .filter(|(_, action)| !matches!(action, Action::Cancel | Action::Stay));
    if let Some((rect, _)) = hovered {
        f.buffer_mut().set_style(rect, t.style(style::Role::Hover));
    }
}

/// `▶ Next  <what to do now>`: the one instruction, in its own row above the key hints.
fn draw_next(f: &mut Frame, row: Rect, s: &State, t: &Theme) {
    let step = next_step::next_step(s);
    let done = matches!(step, next_step::Step::Done);
    let arrow = if t.glyphs == theme::Glyphs::Ascii {
        ">"
    } else {
        "▶"
    };
    let lead = if done {
        String::new()
    } else {
        format!("{arrow} Next  ")
    };
    let room = (row.width as usize).saturating_sub(lead.chars().count());
    let text = widgets::fit(t, &next_step::sentence(&step), room);
    let spans = if done {
        vec![Span::styled(text, t.style(style::Role::Ok))]
    } else {
        vec![
            Span::styled(
                lead,
                t.style(style::Role::Bad)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            ),
            Span::styled(text, t.style(style::Role::Text)),
        ]
    };
    f.render_widget(Paragraph::new(Line::from(spans)), row);
}

fn approval_overlay_width(terminal_width: u16) -> u16 {
    76.min(terminal_width)
}

/// A centred box. A click outside it closes the overlay; a click inside keeps it open.
fn draw_overlay(f: &mut Frame, area: Rect, o: &Overlay, s: &State, t: &Theme, hits: &mut HitMap) {
    let (title, lines, w, h): (String, Vec<Line>, u16, u16) = match o {
        Overlay::Help => (
            "Help".into(),
            help::lines(&s.query),
            76,
            area.height.saturating_sub(4),
        ),
        Overlay::Palette => {
            let rows = palette::entries(&s.query);
            let mut lines = vec![Line::from(format!("> {}_", s.query))];
            lines.extend(rows.iter().enumerate().map(|(i, (_, name))| {
                Line::from(format!("{} {name}", if i == s.cursor { ">" } else { " " }))
            }));
            if rows.is_empty() {
                lines.push(Line::from("  nothing matches"));
            }
            (
                "Quick actions".into(),
                lines,
                50,
                (rows.len() as u16 + 4).min(area.height),
            )
        }
        Overlay::Confirm(state::Confirm::ApproveTask(a)) => {
            let w = approval_overlay_width(area.width);
            let lines = home::approval_lines(
                t,
                a,
                s.cursor != 0,
                usize::from(w.saturating_sub(4)),
                area.height,
            );
            let h = lines.len() as u16 + 2;
            ("Approve merge?".into(), lines, w, h)
        }
        Overlay::Confirm(state::Confirm::ApproveStart(a)) => {
            let w = approval_overlay_width(area.width);
            let lines =
                home::start_approval_lines(a, s.cursor != 0, usize::from(w.saturating_sub(4)));
            let h = lines.len() as u16 + 2;
            ("Start this task?".into(), lines, w, h)
        }
        Overlay::Confirm(state::Confirm::Discard) => (
            "Discard changes?".into(),
            vec![Line::from("You have unsaved changes. Quit anyway? (y / n)")],
            56,
            5,
        ),
        Overlay::Confirm(state::Confirm::SampleTask) => (
            "Run a sample task?".into(),
            vec![
                Line::from("This starts your builder and reviewer agents on a throwaway"),
                Line::from("repository, so it uses your own agent subscriptions or keys."),
                Line::from("Your repository is not touched; the throwaway one is deleted after."),
                Line::from("Run it? (y / n)"),
            ],
            72,
            8,
        ),
        Overlay::Confirm(state::Confirm::Install) => (
            "Install Herdr?".into(),
            vec![
                Line::from("This runs on your terminal:"),
                Line::from(format!("  {}", fix::INSTALL_HERDR.0)),
                Line::from(format!("Source: {}", fix::INSTALL_HERDR.1)),
                Line::from("Run it? (y / n)"),
            ],
            72,
            8,
        ),
        Overlay::Confirm(c @ (state::Confirm::InstallTool(_) | state::Confirm::Pull(_))) => {
            let (title, text) = install::dialog_text(c);
            let h = text.len() as u16 + 2;
            (title, text.into_iter().map(Line::from).collect(), 88, h)
        }
        Overlay::Fix(d) => {
            let mut lines = vec![Line::from(d.detail.clone()), Line::from("")];
            lines.extend(d.fixes.iter().enumerate().map(|(i, x)| {
                Line::from(format!(
                    "{} {}. {}",
                    if i == s.cursor { ">" } else { " " },
                    i + 1,
                    x.label()
                ))
            }));
            lines.push(Line::from(""));
            lines.push(Line::from("Enter runs the chosen one. Esc closes."));
            (d.title.clone(), lines, 88, d.fixes.len() as u16 + 6)
        }
        Overlay::Connect(c) => {
            let (title, text) = connect::overlay_text(s, c, t.glyphs == theme::Glyphs::Ascii);
            let h = text.len() as u16 + 2;
            (title, text.into_iter().map(Line::from).collect(), 88, h)
        }
        Overlay::Failure(id) => {
            let (title, text) = connect::failure_text(s, id, t.glyphs == theme::Glyphs::Ascii);
            let h = text.len() as u16 + 2;
            (title, text.into_iter().map(Line::from).collect(), 72, h)
        }
    };
    let w = w.min(area.width);
    let h = h.min(area.height).max(3);
    let r = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    hits.add(area, Action::Cancel);
    hits.add(r, Action::Stay);
    let rows = match o {
        Overlay::Fix(d) => d.fixes.len(),
        Overlay::Connect(c) => connect::clickable_rows(s, c),
        _ => 0,
    };
    for i in 0..rows {
        hits.add(
            Rect::new(r.x + 1, r.y + 3 + i as u16, r.width.saturating_sub(2), 1),
            Action::Select(i),
        );
    }
    // The approval boxes end in "No   Yes (y)": the left part answers No, the rest Yes, so a click
    // reaches the same two answers as the keys. The row is the last one inside the border.
    if matches!(
        o,
        Overlay::Confirm(state::Confirm::ApproveTask(_) | state::Confirm::ApproveStart(_))
    ) && r.height >= 3
        && r.width >= 20
    {
        let row_y = r.y + r.height - 2;
        let left = r.x + 2;
        hits.add(Rect::new(left, row_y, 7, 1), Action::No);
        hits.add(Rect::new(left + 7, row_y, 10, 1), Action::Yes);
    }
    f.render_widget(Clear, r);
    // A dialog sits on Surface in truecolor; its frame stays at every depth.
    f.render_widget(
        Block::new().style(t.backdrop().patch(t.style(style::Role::Surface))),
        r,
    );
    let scroll = if matches!(o, Overlay::Help) {
        s.cursor as u16
    } else {
        0
    };
    let p = Paragraph::new(lines)
        .scroll((scroll, 0))
        .block(widgets::panel(t, &title, true));
    // Only the help wraps: the other overlays map clicks to fixed rows.
    let p = if matches!(o, Overlay::Help) {
        p.wrap(Wrap { trim: false })
    } else {
        p
    };
    f.render_widget(p, r);
}

/// Stop every background command and what it started (the one place the loop's exits share).
pub fn shutdown(jobs: &mut crate::job::JobSet) -> bool {
    jobs.kill_all()
}

/// Dropped on every way out of `run` (including an error return), it stops the background commands.
struct JobGuard(Arc<Mutex<crate::job::JobSet>>);

impl Drop for JobGuard {
    fn drop(&mut self) {
        shutdown(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// SIGINT and SIGTERM set the returned flag; the loop sees it and returns, so `TermGuard` drops and
/// `JobGuard` stops the jobs. SIGHUP (the terminal went away) cannot wait for the loop: reading from
/// a dead terminal can spin inside the event reader, where the loop would never see a flag. A watcher
/// thread stops the jobs (each runs in its own process group, which a hangup does not reach) and
/// ends the process. SIGHUP cleanup is best effort if the job lock remains held; uncatchable
/// termination cannot clean up. Windows has no SIGTERM or SIGHUP; Ctrl-C arrives as a key event.
fn watch_signals(jobs: &Arc<Mutex<crate::job::JobSet>>) -> std::io::Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        let hup = Arc::new(AtomicBool::new(false));
        let (watched, jobs) = (hup.clone(), jobs.clone());
        std::thread::spawn(move || {
            while !watched.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
            }
            // A lock held for good must not keep the process alive: try for a second, then go.
            for _ in 0..20 {
                match jobs.try_lock() {
                    Ok(mut set) => {
                        shutdown(&mut set);
                        break;
                    }
                    Err(std::sync::TryLockError::Poisoned(p)) => {
                        shutdown(&mut p.into_inner());
                        break;
                    }
                    Err(std::sync::TryLockError::WouldBlock) => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
            std::process::exit(129);
        });
        signal_hook::flag::register(signal_hook::consts::SIGHUP, hup)?;
        for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            signal_hook::flag::register(sig, Arc::clone(&stop))?;
        }
    }
    #[cfg(not(unix))]
    let _ = jobs;
    Ok(stop)
}

/// During key entry or storage, a paste belongs only to the key dialog. Otherwise it goes to the
/// field being edited.
fn route_paste(s: &mut State, text: &mut String) {
    if connect::key_overlay(s) || s.tools.storing.is_some() {
        connect::paste(s, text);
        // Erase the event buffer we own. This cannot erase copies made by Crossterm, the
        // terminal, the clipboard, or during the handoff through the OS pipe.
        drop(igris_core::secret::Secret::new(std::mem::take(text)));
    } else if let Some(c) = &mut s.chain {
        c.paste(text);
    } else if s.screen == Screen::Home && s.overlay.is_none() && s.home_view.focused {
        s.home_view.input.paste_exact(text);
    } else {
        pipeline_screen::paste(s, text);
        tools_screen::paste(s, text);
    }
}

fn context(s: &State) -> Context {
    match s.overlay {
        Some(Overlay::Confirm(_)) => Context::Dialog,
        Some(Overlay::Fix(_) | Overlay::Failure(_)) => Context::List,
        // The key is typed here: plain letters are text, not commands.
        Some(Overlay::Connect(_)) if connect::entering(s) => Context::Input,
        Some(Overlay::Connect(_)) => Context::List,
        // Both take typed text (the filter), so plain letters are not commands there.
        Some(Overlay::Palette | Overlay::Help) => Context::Input,
        None if pipeline_screen::editing(s) || tools_screen::editing(s) => Context::Input,
        None => Context::List,
    }
}

fn new_run_id() -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let counter = COUNTER
        .try_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |value| value.checked_add(1),
        )
        .expect("run ID counter exhausted");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    run_id_parts(
        now.as_secs(),
        now.subsec_nanos(),
        std::process::id(),
        counter,
    )
}

fn run_id_parts(secs: u64, nanos: u32, pid: u32, counter: u64) -> String {
    // 24 characters after the dash, so `ib-` + suffix fits a Herdr agent name (32 at most).
    format!("t{secs}-{pid:08x}{:08x}{nanos:08x}", counter as u32)
}

fn event_key(s: &mut State, k: event::KeyEvent) -> Option<Action> {
    if matches!(
        s.overlay,
        Some(Overlay::Confirm(
            state::Confirm::ApproveTask(_) | state::Confirm::ApproveStart(_)
        ))
    ) && k.modifiers == event::KeyModifiers::NONE
    {
        match k.code {
            event::KeyCode::Enter => {
                return Some(if s.cursor == 0 {
                    Action::No
                } else {
                    Action::Yes
                });
            }
            event::KeyCode::Left | event::KeyCode::Up => {
                s.cursor = 0;
                return None;
            }
            event::KeyCode::Right | event::KeyCode::Down => {
                s.cursor = 1;
                return None;
            }
            _ => {}
        }
    }
    if s.screen == Screen::Home && s.overlay.is_none() && s.chain.is_none() {
        if s.home_view.focused {
            if k.code == event::KeyCode::Char('c')
                && k.modifiers.contains(event::KeyModifiers::CONTROL)
            {
                return Some(Action::Quit);
            }
            return match s.home_view.input.handle(k) {
                input::InputEvent::Commit => Some(Action::SubmitTask),
                input::InputEvent::Cancel => {
                    s.home_view.focused = false;
                    None
                }
                _ => None,
            };
        }
        if k.code == event::KeyCode::Char('a') && k.modifiers == event::KeyModifiers::NONE {
            return Some(Action::ApproveTask);
        }
        if k.code == event::KeyCode::Char('o') && k.modifiers == event::KeyModifiers::NONE {
            return Some(Action::OpenAgent);
        }
        if k.code == event::KeyCode::Char('n') && k.modifiers == event::KeyModifiers::NONE {
            s.home_view.focused = true;
            return None;
        }
    }
    if s.overlay.is_none()
        && s.chain
            .as_ref()
            .is_some_and(|c| c.step == chain::model::Step::End)
        && k.code == event::KeyCode::Enter
    {
        return Some(Action::Goto(Screen::Home));
    }
    if !connect::key_overlay(s)
        && let Some(c) = s.chain.as_mut()
    {
        if k.code == event::KeyCode::Enter && s.snapshot.is_some() {
            return Some(Action::ChainConfirm);
        }
        return chain::key(c, s.snapshot.as_ref(), k);
    }
    let action = key_to_action(context(s), k);
    if action.is_none() && s.overlay.is_none() && pipeline_screen::editing(s) {
        pipeline_screen::edit_key(s, k);
        None
    } else if action.is_none() && s.overlay.is_none() && tools_screen::editing(s) {
        tools_screen::edit_key(s, k);
        None
    } else {
        action.or_else(|| type_key(s, k))
    }
}

fn initial_state(size: (u16, u16), opts: &Opts) -> State {
    initial_state_for_home(size, opts, &igris_core::decide::igris_home())
}

fn initial_state_for_home(size: (u16, u16), opts: &Opts, task_home: &std::path::Path) -> State {
    let mut state = State::new(size);
    state.repo = resolve_repo(&opts.repo);
    state.home = igris_core::platform::home();
    if opts.home {
        state.home_view = home::HomeUi::load(task_home, &state.repo);
        state.screen = Screen::Home;
    } else {
        state.chain = Some(chain::model::ChainUi::new());
    }
    state
}

fn home_attach_allowed(cfg: &igris_core::config::Config, name: &str) -> Result<(), String> {
    if let Some(machine) = &cfg.herdr.machine {
        return Err(format!(
            "This task runs on Herdr machine {machine}; open Herdr there."
        ));
    }
    if cfg.herdr.bin != "herdr" {
        return Err(format!(
            "Home uses `herdr` from PATH only and this task uses a custom Herdr binary; open Herdr yourself and look for {name}."
        ));
    }
    // Herdr 0.9.5: "direct terminal attach is not supported on Windows yet".
    if cfg!(windows) {
        return Err(format!(
            "Herdr cannot attach to an agent on Windows yet; open Herdr (`herdr`) and look for {name}."
        ));
    }
    Ok(())
}

pub fn run(opts: Opts) -> Result<(), Box<dyn Error>> {
    let mouse = !opts.no_mouse && std::env::var("IGRIS_NO_MOUSE").as_deref() != Ok("1");
    let theme = Theme::detect(&Env::from_process());
    // Background commands: the guard stops them on every way out of this function.
    let jobs = Arc::new(Mutex::new(crate::job::JobSet::default()));
    let _jobs_guard = JobGuard(jobs.clone());
    let stop = watch_signals(&jobs)?;
    let _guard = term::TermGuard::enter(mouse)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    let size = ratatui::crossterm::terminal::size()?;
    let mut state = initial_state(size, &opts);
    // A blocked sample keeps its throwaway repository for `igris continue`: remove it on the way out.
    let _clear = sample::Clear;
    let mut hits = HitMap::default();
    let started = std::time::Instant::now();
    let (tx, rx) = std::sync::mpsc::channel();
    let activity = Arc::new(Mutex::new(crate::activity::Activity::default()));
    state.detecting = true;
    detect_worker::spawn_real(tx.clone());
    let log_worker = home::LogWorker::start(igris_core::decide::igris_home(), state.repo.clone());
    let mut selected_log = None;
    let mut next_task_job = 0x8000_0000u32;
    let mut last_launch_poll = std::time::Instant::now() - Duration::from_secs(1);
    loop {
        if last_launch_poll.elapsed() >= Duration::from_millis(300) {
            state
                .home_view
                .refresh_launches(&igris_core::decide::igris_home(), &state.repo);
            last_launch_poll = std::time::Instant::now();
        }
        let selected = if state.screen == Screen::Home {
            state.home_view.selected_id().map(str::to_owned)
        } else {
            None
        };
        if selected != selected_log {
            log_worker.select(selected.clone());
            selected_log = selected;
        }
        while let Some(view) = log_worker.receive() {
            state.home_view.apply_log(view);
        }
        while let Ok(m) = rx.try_recv() {
            state.apply(m);
        }
        if state.start_requested_scan() == Effect::Rescan {
            detect_worker::spawn_real(tx.clone());
        }
        // Start the live checks the Verify step queued.
        for id in std::mem::take(&mut state.verify.queue) {
            if let Effect::Check(id) = connect::start_check(&mut state, id) {
                let mut set = jobs.lock().unwrap_or_else(PoisonError::into_inner);
                connect::spawn_check(&mut set, &tx, &activity, &state, id);
            }
        }
        // The chain's Test question opens with the doctor's checks.
        if chain::start_due(&mut state) {
            detect_worker::spawn_checks(tx.clone(), state.repo.clone());
        }
        // Time, not loop turns: mouse movement must not speed the animation up.
        state.tick = (started.elapsed().as_millis() / 100) as usize;
        chain::sync(&mut state);
        terminal.draw(|f| {
            // Confirmations use the dimensions of the frame the user can see.
            state.size = (f.area().width, f.area().height);
            draw(f, &state, &theme, &mut hits);
        })?;
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let action = match event::read()? {
            Event::Key(k) if k.kind != KeyEventKind::Release => event_key(&mut state, k),
            Event::Mouse(m) if state.chain.is_some() => match m.kind {
                MouseEventKind::Down(MouseButton::Left) => hits.at(m.column, m.row),
                _ => None,
            },
            Event::Paste(mut text) => {
                route_paste(&mut state, &mut text);
                None
            }
            Event::Mouse(m) => match m.kind {
                MouseEventKind::Down(MouseButton::Left) => hits.at(m.column, m.row),
                MouseEventKind::ScrollUp => Some(Action::Up),
                MouseEventKind::ScrollDown => Some(Action::Down),
                MouseEventKind::Moved => {
                    state.hover = Some((m.column, m.row));
                    None
                }
                _ => None,
            },
            _ => None,
        };
        if action.is_some() {
            state.toast = None;
        }
        match action.map(|a| update(&mut state, a)) {
            Some(Effect::Quit) => break,
            Some(effect @ (Effect::SubmitTask(_) | Effect::StartApproved(_))) => {
                // A start approval runs exactly the text the box showed, and only while the held
                // task is still held with that text.
                let picked = match effect {
                    Effect::StartApproved(a) => {
                        let home = state.home_view.home_dir();
                        if home.is_some_and(|h| state.home_view.start_approval_still_holds(h, &a)) {
                            Some((a.task, true, Some(a.id), a.config))
                        } else {
                            state.home_view.open_notice(
                                "That task changed or is no longer held; look at it again.",
                            );
                            None
                        }
                    }
                    Effect::SubmitTask(task) => Some((task, false, None, None)),
                    _ => None,
                };
                if let Some((task, approved, held, config)) = picked {
                    let result = std::env::current_exe();
                    match result {
                        Ok(exe) => {
                            let run_id = new_run_id();
                            let id = crate::job::JobId(next_task_job);
                            next_task_job = if next_task_job == u32::MAX - 1 {
                                0x8000_0000
                            } else {
                                next_task_job + 1
                            };
                            // One start per held task, even with two Homes open: the claim is taken
                            // before anything runs, and nothing starts without it.
                            if let Some(held) = &held {
                                let claimed = state
                                    .home_view
                                    .home_dir()
                                    .is_some_and(|h| home::claim_start(h, held, &run_id).is_ok());
                                if !claimed {
                                    state.home_view.open_notice(
                                    "That task was already started, or its start could not be recorded.",
                                );
                                    continue;
                                }
                                state.home_view.starting_held(
                                    id,
                                    run_id.clone(),
                                    task.clone(),
                                    held.clone(),
                                );
                            } else {
                                state.home_view.starting(id, run_id.clone(), task.clone());
                            }
                            jobs.lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .spawn_task(
                                    tx.clone(),
                                    id,
                                    crate::job::TaskJob {
                                        exe,
                                        task,
                                        repo: state.repo.clone(),
                                        run_id,
                                        approved,
                                        config,
                                    },
                                    activity.clone(),
                                );
                        }
                        Err(e) => {
                            state.home_view.notice = Some(format!(
                                "Could not start task: {}",
                                crate::clean::strip_escapes(&e.to_string())
                            ))
                        }
                    }
                }
            }
            Some(Effect::MergeTask(task_id, sha)) => match std::env::current_exe() {
                Ok(exe) => {
                    let id = crate::job::JobId(next_task_job);
                    next_task_job = if next_task_job == u32::MAX - 1 {
                        0x8000_0000
                    } else {
                        next_task_job + 1
                    };
                    state.home_view.merging(id);
                    jobs.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .spawn_merge(tx.clone(), id, exe, state.repo.clone(), task_id, sha);
                }
                Err(e) => state
                    .home_view
                    .open_notice(&format!("Could not start merge: {e}")),
            },
            Some(Effect::OpenAgent(name)) => {
                let config = igris_core::config::Config::load(
                    &state.repo,
                    state.home_view.selected_config(),
                );
                let allowed = config
                    .map_err(|e| e.to_string())
                    .and_then(|cfg| home_attach_allowed(&cfg, &name));
                if let Err(reason) = allowed {
                    state.home_view.open_notice(&reason);
                } else if crate::doctor::which("herdr").is_none() {
                    state
                        .home_view
                        .open_notice("Herdr is not installed or not on PATH.");
                } else {
                    let result = attached::open_agent(&name, mouse)?;
                    terminal.clear()?;
                    match result {
                        Ok(status) if status.success() => state.home_view.notice = None,
                        Ok(status) => state.home_view.open_notice(&format!(
                            "Herdr exited with {status}; open Herdr and look for {name}"
                        )),
                        Err(error) => state.home_view.open_notice(&format!(
                            "Could not open agent: {error}; open Herdr and look for {name}"
                        )),
                    }
                }
            }
            Some(Effect::Rescan) => detect_worker::spawn_real(tx.clone()),
            Some(Effect::RunAttached(argv)) => {
                let result = attached::run_attached(argv, mouse);
                terminal.clear()?; // the screen was the child's meanwhile
                state.finish_attached(argv[0], result);
            }
            Some(Effect::Check(id)) => {
                let mut set = jobs.lock().unwrap_or_else(PoisonError::into_inner);
                connect::spawn_check(&mut set, &tx, &activity, &state, id);
            }
            Some(Effect::Install(id)) => {
                let mut set = jobs.lock().unwrap_or_else(PoisonError::into_inner);
                install::spawn_install(&mut set, &tx, &activity, id);
            }
            Some(Effect::Pull(i)) => {
                let mut set = jobs.lock().unwrap_or_else(PoisonError::into_inner);
                install::spawn_pull(&mut set, &tx, &activity, i);
            }
            Some(Effect::StoreKey(argv)) => {
                let mut set = jobs.lock().unwrap_or_else(PoisonError::into_inner);
                connect::spawn_store(&mut set, &tx, &activity, &mut state, argv);
            }
            Some(Effect::CancelStore) => {
                let set = jobs.lock().unwrap_or_else(PoisonError::into_inner);
                set.cancel(connect::STORE_JOB);
            }
            Some(Effect::RunChecks) => detect_worker::spawn_checks(tx.clone(), state.repo.clone()),
            Some(Effect::RunSample) => {
                detect_worker::spawn_sample(tx.clone(), state.repo.clone(), None)
            }
            Some(Effect::ResumeSample(id)) => {
                detect_worker::spawn_sample(tx.clone(), state.repo.clone(), Some(id))
            }
            Some(Effect::Write(change)) => {
                let result =
                    apply::apply(&change).map_err(|e| format!("{}: {e}", change.path.display()));
                state.finish_apply(result);
            }
            Some(Effect::Copy(text, then)) => {
                use std::io::Write;
                let mut out = std::io::stdout();
                let _ = out
                    .write_all(fix::osc52(&text).as_bytes())
                    .and_then(|_| out.flush());
                // Not every terminal allows OSC 52, so the command is also in words.
                state.toast = Some(copied_toast(&text, then));
            }
            _ => {}
        }
        // After the key and its effect: the Link question shows the file as it is now.
        chain::plan(&mut state);
    }
    drop(terminal);
    let mut held = jobs.lock().unwrap_or_else(PoisonError::into_inner);
    let merge_running = held.merge_running();
    let stopped_task = shutdown(&mut held);
    drop(held);
    drop(_jobs_guard);
    drop(_guard);
    write_task_interruption(stopped_task, &mut std::io::stdout())?;
    write_merge_interruption(merge_running, &mut std::io::stdout())?;
    write_store_interruption(&state, &mut std::io::stdout())?;
    Ok(())
}

/// The toast after a copy. `then` (what the user does next, for an install: run it, then rescan)
/// comes first, so a narrow terminal cuts the end of the line and not the step. The command stays
/// in words because not every terminal allows OSC 52.
fn copied_toast(text: &str, then: Option<&str>) -> String {
    let next = then.map(|t| format!("{t} ")).unwrap_or_default();
    format!("{next}Copied: {text}  (if your terminal blocks copying, run it yourself)")
}

fn write_store_interruption(state: &State, out: &mut impl std::io::Write) -> std::io::Result<()> {
    if state.tools.storing.is_some() {
        writeln!(out, "Key storage was interrupted; its result is unknown.")?;
    }
    Ok(())
}

fn write_merge_interruption(running: bool, out: &mut impl std::io::Write) -> std::io::Result<()> {
    if running {
        writeln!(
            out,
            "A merge was still running and will finish on its own; check igris status."
        )?;
    }
    Ok(())
}

fn write_task_interruption(stopped: bool, out: &mut impl std::io::Write) -> std::io::Result<()> {
    if stopped {
        writeln!(
            out,
            "The task was stopped; any saved report is kept. Herdr's panes may still run; see igris status and igris continue."
        )?;
    }
    Ok(())
}

/// The repository the app works on: the top of the git work tree the folder is in, so the config
/// it writes is the one `igris run` and `igris doctor` read. Outside a repository, the folder as given.
fn resolve_repo(repo: &std::path::Path) -> PathBuf {
    igris_core::git::toplevel(repo).unwrap_or_else(|_| repo.to_path_buf())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    fn task_shutdown_fixture(dir: &std::path::Path, mode: &str) -> std::io::Result<()> {
        let exe = dir.join("fake-task");
        let script = format!(
            "#!/bin/sh\necho $$ > '{0}/pid'\nsleep 300 &\necho $! > '{0}/grandchild'\nwait\n",
            dir.display()
        );
        let jobs = Arc::new(Mutex::new(crate::job::JobSet::default()));
        let _guard = JobGuard(jobs.clone());
        if mode == "hup" {
            watch_signals(&jobs)?;
        }
        let _rx = crate::job::spawn_test_script(
            &mut jobs.lock().unwrap(),
            crate::job::JobId(42),
            crate::job::TaskJob {
                exe,
                task: "task".into(),
                repo: dir.into(),
                run_id: "id".into(),
                approved: false,
                config: None,
            },
            &script,
            Arc::new(Mutex::new(crate::activity::Activity::default())),
        );
        for _ in 0..300 {
            if dir.join("grandchild").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(dir.join("grandchild").exists());
        if mode == "hup" {
            std::process::Command::new("kill")
                .args(["-HUP", &std::process::id().to_string()])
                .status()?;
            loop {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        if mode == "error" {
            return Err(std::io::Error::other("terminal error"));
        }
        assert!(
            shutdown(&mut jobs.lock().unwrap()),
            "quit must report the stopped task"
        );
        Ok(())
    }

    #[test]
    fn home_refuses_remote_herdr() {
        let mut cfg = igris_core::config::Config::default();
        cfg.herdr.machine = Some("remote".into());
        assert_eq!(
            super::home_attach_allowed(&cfg, "ib-123").unwrap_err(),
            "This task runs on Herdr machine remote; open Herdr there."
        );
    }

    #[test]
    fn home_refuses_custom_herdr() {
        let mut cfg = igris_core::config::Config::default();
        cfg.herdr.bin = "custom".into();
        let notice = super::home_attach_allowed(&cfg, "ib-123").unwrap_err();
        assert!(
            notice.contains("Home uses `herdr` from PATH only"),
            "{notice}"
        );
        assert!(notice.contains("custom Herdr binary"), "{notice}");
        assert!(notice.contains("ib-123"), "{notice}");
        assert!(!notice.contains("trust"), "{notice}");
    }

    /// Herdr 0.9.5 on Windows: "direct terminal attach is not supported on Windows yet".
    #[cfg(windows)]
    #[test]
    fn home_says_herdr_cannot_attach_on_windows() {
        let notice = super::home_attach_allowed(&igris_core::config::Config::default(), "ib-123")
            .unwrap_err();
        assert!(notice.contains("Windows"), "{notice}");
        assert!(notice.contains("ib-123"), "{notice}");
    }

    #[test]
    fn home_open_key_is_a_command_only_outside_task_input() {
        let mut state = State::new((80, 24));
        state.screen = Screen::Home;
        let key = event::KeyEvent::new(event::KeyCode::Char('o'), event::KeyModifiers::NONE);
        assert_eq!(event_key(&mut state, key), Some(Action::OpenAgent));
        assert_eq!(update(&mut state, Action::OpenAgent), Effect::None);
        assert!(
            state
                .home_view
                .notice
                .as_deref()
                .unwrap()
                .contains("Select")
        );
        state.home_view.focused = true;
        assert_eq!(event_key(&mut state, key), None);
        assert_eq!(state.home_view.input.value(), "o");
    }

    #[cfg(unix)]
    #[test]
    fn home_task_shutdown_paths_reap_the_child_and_keep_the_report() {
        if let Ok(dir) = std::env::var("IGRIS_TEST_HUP_DIR") {
            task_shutdown_fixture(std::path::Path::new(&dir), "hup").unwrap();
            return;
        }
        for mode in ["quit", "error", "hup"] {
            let dir = igris_core::testdir::make(&format!("task-shutdown-{mode}"));
            let report = dir.join("report.json");
            std::fs::write(&report, "saved report").unwrap();
            if mode == "hup" {
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "tui::tests::home_task_shutdown_paths_reap_the_child_and_keep_the_report",
                        "--nocapture",
                    ])
                    .env("IGRIS_TEST_HUP_DIR", &dir)
                    .status()
                    .unwrap();
                assert_eq!(status.code(), Some(129));
            } else {
                let result = task_shutdown_fixture(&dir, mode);
                assert_eq!(result.is_err(), mode == "error");
            }
            let pid = std::fs::read_to_string(dir.join("pid")).unwrap();
            let grandchild = std::fs::read_to_string(dir.join("grandchild")).unwrap();
            assert!(
                !std::process::Command::new("kill")
                    .args(["-0", pid.trim()])
                    .status()
                    .unwrap()
                    .success(),
                "{mode}: child not reaped"
            );
            for _ in 0..100 {
                let stat = std::process::Command::new("ps")
                    .args(["-o", "stat=", "-p", grandchild.trim()])
                    .output()
                    .unwrap();
                if !stat.status.success()
                    || String::from_utf8_lossy(&stat.stdout)
                        .trim()
                        .starts_with('Z')
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let stat = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", grandchild.trim()])
                .output()
                .unwrap();
            assert!(
                !stat.status.success()
                    || String::from_utf8_lossy(&stat.stdout)
                        .trim()
                        .starts_with('Z'),
                "{mode}: grandchild alive"
            );
            assert_eq!(std::fs::read_to_string(report).unwrap(), "saved report");
        }
    }
    #[test]
    fn quitting_with_a_pending_store_prints_an_unknown_result_notice() {
        use super::connect::{Connect, Step};
        let mut state = super::State::new((80, 24));
        let mut output = Vec::new();
        super::write_store_interruption(&state, &mut output).unwrap();
        assert!(output.is_empty());
        state.tools.storing = Some(Connect {
            tool: "codex",
            step: Step::Cancelling,
            cursor: 0,
        });
        super::write_store_interruption(&state, &mut output).unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "Key storage was interrupted; its result is unknown.\n"
        );
    }
    use super::*;

    #[test]
    fn quitting_with_a_running_home_task_explains_what_was_kept() {
        let mut output = Vec::new();
        write_task_interruption(false, &mut output).unwrap();
        assert!(output.is_empty());
        write_task_interruption(true, &mut output).unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "The task was stopped; any saved report is kept. Herdr's panes may still run; see igris status and igris continue.\n"
        );
    }

    #[test]
    fn quitting_with_a_running_merge_explains_it_will_finish() {
        let mut output = Vec::new();
        write_merge_interruption(false, &mut output).unwrap();
        assert!(output.is_empty());
        write_merge_interruption(true, &mut output).unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "A merge was still running and will finish on its own; check igris status.\n"
        );
    }

    #[test]
    fn the_copy_toast_puts_the_next_step_before_the_command() {
        assert_eq!(
            copied_toast("npm i x", Some("Run it, then press r to re-scan.")),
            "Run it, then press r to re-scan. Copied: npm i x  (if your terminal blocks copying, run it yourself)"
        );
        assert_eq!(
            copied_toast("npm i x", None),
            "Copied: npm i x  (if your terminal blocks copying, run it yourself)"
        );
    }

    #[test]
    fn a_copied_install_line_still_shows_press_r_at_80x24() {
        let mut s = scanned((80, 24));
        s.screen = Screen::Tools;
        let line =
            install::script_line(crate::catalog::tool("claude").unwrap(), cfg!(windows)).unwrap();
        s.toast = Some(copied_toast(line, Some(install::THEN_RESCAN)));
        let (text, _) = render(80, 24, &s);
        assert!(text.contains("press r to re-scan"), "{text}");
    }
    #[test]
    fn the_docs_link_of_an_agent_without_a_command_is_visible_at_80x24() {
        let mut s = scanned((80, 24));
        s.screen = Screen::Tools;
        let t = crate::catalog::tool("qodercli").unwrap();
        install::offer(&mut s, t);
        let (text, _) = render(80, 24, &s);
        assert!(
            text.contains(t.docs),
            "the toast keeps the vendor's page in view: {text}"
        );
    }

    use ratatui::backend::TestBackend;

    #[test]
    fn guided_setup_masks_a_pasted_key_and_keeps_it_out_of_history_and_descriptions() {
        use crate::tui::chain::model::{ChainUi, Step};
        use crate::tui::tools_screen::tests::{app, snap};
        use igris_detect::Login::{LoggedIn, LoggedOut};

        const KEY: &str = "sample-key-105";
        let mut s = app(
            snap(&[("codex", true, LoggedOut), ("claude", true, LoggedIn)]),
            None,
        );
        let snap = s.snapshot.clone().unwrap();
        let mut chain = ChainUi::new();
        chain.assistant = Some("cli".into());
        chain.builder = Some("codex".into());
        chain.reviewer = Some("claude".into());
        chain.settle(&snap);
        assert_eq!(chain.step, Step::Connect);
        let at = chain
            .choices(&snap)
            .iter()
            .position(|choice| choice.label == "Store a key")
            .expect("Codex should offer masked key entry in guided setup");
        let history = chain.history(&snap);
        s.chain = Some(chain);
        s.tools.edit = Some(tools_screen::Edit::Filter);

        route_paste(&mut s, &mut KEY.to_string());
        assert!(s.tools.key.value().is_empty(), "there is no open field");
        update(&mut s, Action::ChainPick(at));
        let open = chain::key(
            s.chain.as_mut().unwrap(),
            Some(&snap),
            event::KeyEvent::new(event::KeyCode::Enter, event::KeyModifiers::NONE),
        )
        .unwrap();
        assert!(!open.describe().contains(KEY));
        assert_eq!(update(&mut s, open), Effect::None);
        assert!(connect::entering(&s));
        route_paste(&mut s, &mut format!("{KEY}\n"));
        let (screen, _) = render(80, 24, &s);
        assert!(screen.contains(&"•".repeat(KEY.len())));
        assert!(!screen.contains(KEY));
        assert!(s.tools.filter.value().is_empty());
        assert_eq!(s.chain.as_ref().unwrap().history(&snap), history);
        assert!(!format!("{:?}", s.tools.key).contains(KEY));

        assert_eq!(update(&mut s, Action::Cancel), Effect::None);
        assert!(!connect::entering(&s));
        assert!(s.tools.key.value().is_empty());
        assert_eq!(update(&mut s, Action::ChainConfirm), Effect::None);
        route_paste(&mut s, &mut KEY.to_string());
        let submit = type_key(
            &mut s,
            event::KeyEvent::new(event::KeyCode::Enter, event::KeyModifiers::NONE),
        )
        .unwrap();
        assert!(!submit.describe().contains(KEY));
        assert_eq!(
            update(&mut s, submit),
            Effect::StoreKey(&["codex", "login", "--with-api-key"])
        );
        assert!(!connect::entering(&s));
        assert_eq!(s.chain.as_ref().unwrap().history(&snap), history);
    }

    #[test]
    fn a_pasted_key_goes_only_to_the_key_entry() {
        use crate::tui::tools_screen::{
            Edit,
            tests::{app, both},
        };
        let mut s = app(both(), None);
        s.tools.edit = Some(Edit::Filter); // a field was being edited when the box opened
        connect::open(&mut s, "codex");
        update(&mut s, Action::Down); // codex rows: Existing login, Log in, API key
        update(&mut s, Action::Down);
        update(&mut s, Action::Activate);
        assert!(connect::entering(&s));
        let mut paste = String::from("sample-paste\n");
        route_paste(&mut s, &mut paste);
        assert!(paste.is_empty());
        assert!(s.tools.key.value() == "sample-paste");
        assert_eq!(s.tools.filter.value(), "", "the filter is drawn on screen");
        s.overlay = None;
        route_paste(&mut s, &mut "abc".to_string());
        assert_eq!(
            s.tools.filter.value(),
            "abc",
            "other pastes still reach their field"
        );
    }

    #[test]
    fn a_model_row_shows_its_pull_command_and_the_dialogs_show_the_exact_command() {
        use crate::catalog::Group;
        use crate::tui::tools_screen::tests::{app, both};
        use igris_detect::fit::{CANDIDATES, Fit, Report, Source, Suggestion};
        let mut s = app(both(), None);
        s.apply(detect_worker::Msg::Fit(Box::new(Report {
            source: Source::Llmfit {
                version: "1.1.21".into(),
            },
            suggestions: vec![Suggestion {
                candidate: &CANDIDATES[0],
                fit: Fit::Good,
                needs_gb: Some(3.0),
                available_gb: Some(8.0),
                tps: None,
            }],
        })));
        s.tools.group = Group::Assistant;
        let at = tools_screen::rows(
            Group::Assistant,
            s.snapshot.as_ref().unwrap(),
            &s.tools,
            None,
        )
        .iter()
        .position(|r| r.model.is_some())
        .unwrap();
        s.tools.cursor[tools_screen::index(Group::Assistant)] = at;
        let (text, _) = render(100, 30, &s);
        assert!(
            text.contains("Pull: ollama pull qwen3:4b-instruct-2507-q4_K_M"),
            "{text}"
        );
        s.overlay = Some(Overlay::Confirm(state::Confirm::Pull(0)));
        let (text, _) = render(100, 30, &s);
        assert!(
            text.contains("Download qwen3:4b-instruct-2507-q4_K_M?"),
            "{text}"
        );
        s.overlay = Some(Overlay::Confirm(state::Confirm::InstallTool("herdr")));
        let (text, _) = render(100, 30, &s);
        let cmd = install::quote_cmd(crate::catalog::tool("herdr").unwrap().install.unwrap());
        assert!(
            text.contains("Install Herdr?") && text.contains(&cmd),
            "{text}"
        );
    }

    #[test]
    fn the_scan_screen_shows_the_fit_line_even_while_your_machine_is_folded() {
        use igris_detect::fit::{CANDIDATES, Fit, Report, Source, Suggestion};
        let mut s =
            crate::tui::tools_screen::tests::app(crate::tui::tools_screen::tests::both(), None);
        s.screen = Screen::Check;
        s.apply(detect_worker::Msg::Fit(Box::new(Report {
            source: Source::Llmfit {
                version: "1.1.21".into(),
            },
            suggestions: vec![Suggestion {
                candidate: &CANDIDATES[0],
                fit: Fit::Marginal,
                needs_gb: None,
                available_gb: None,
                tps: None,
            }],
        })));
        let machine = s
            .check
            .view
            .as_ref()
            .and_then(|v| v.groups.iter().position(|g| g.id == "machine"))
            .unwrap();
        assert!(!s.check.open[machine], "the group is folded");
        let (text, _) = render(100, 30, &s);
        assert!(
            text.contains("Local models: Qwen3-4B-Instruct-2507 fits tightly"),
            "{text}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn quitting_during_an_install_kills_the_child() {
        use std::process::Command;
        static SLOW: &[&str] = &["sh", "-c", "sleep 60177 & wait"];
        let alive = || {
            Command::new("pgrep")
                .args(["-f", "sleep 60177"])
                .output()
                .is_ok_and(|o| o.status.success())
        };
        let until = |want: bool| {
            (0..100).any(|_| {
                std::thread::sleep(Duration::from_millis(50));
                alive() == want
            })
        };
        let (tx, _rx) = std::sync::mpsc::channel();
        let log = Arc::new(Mutex::new(crate::activity::Activity::default()));
        let mut jobs = crate::job::JobSet::default();
        jobs.spawn(
            tx,
            crate::job::JobId(install::INSTALL_BASE),
            SLOW,
            Duration::from_secs(600),
            log,
        );
        assert!(until(true), "the install never started");
        shutdown(&mut jobs);
        assert!(until(false), "the install outlived shutdown");
    }

    #[test]
    fn typing_a_key_makes_every_letter_text_not_a_command() {
        let at = |step| {
            let mut s = State::new((100, 30));
            s.overlay = Some(Overlay::Connect(connect::Connect {
                tool: "codex",
                step,
                cursor: 0,
            }));
            s
        };
        let entry = at(connect::Step::Entry(&["codex", "login", "--with-api-key"]));
        assert_eq!(context(&entry), Context::Input);
        for c in ['q', 'r', 's', 'c', 'f'] {
            let k = ratatui::crossterm::event::KeyEvent::new(
                ratatui::crossterm::event::KeyCode::Char(c),
                ratatui::crossterm::event::KeyModifiers::NONE,
            );
            assert_eq!(
                key_to_action(context(&entry), k),
                None,
                "{c} would be a command"
            );
        }
        assert_eq!(context(&at(connect::Step::Methods)), Context::List);
        assert_eq!(context(&at(connect::Step::Hint)), Context::List);
        let mut failure = State::new((100, 30));
        failure.overlay = Some(Overlay::Failure("claude"));
        assert_eq!(context(&failure), Context::List);
    }

    #[test]
    fn the_failure_box_and_the_method_list_are_drawn_and_the_rows_clickable() {
        use crate::tui::tools_screen::{CheckState, Failure};
        let mut s =
            crate::tui::tools_screen::tests::app(crate::tui::tools_screen::tests::both(), None);
        s.tools.checks.insert(
            "claude".into(),
            CheckState::Failed(Failure {
                reason: "not logged in".into(),
                unchanged: "no setting was changed.".into(),
                fix: Some("claude auth login".into()),
            }),
        );
        s.overlay = Some(Overlay::Failure("claude"));
        let (text, _) = render(100, 30, &s);
        for want in [
            "✗ claude: not logged in.",
            "Unchanged: no setting was changed.",
            "Fix: claude auth login",
        ] {
            assert!(text.contains(want), "{want} missing:\n{text}");
        }
        connect::open(&mut s, "claude");
        let (text, hits) = render(100, 30, &s);
        assert!(
            text.contains("Connect Claude Code") && text.contains("1. Existing login"),
            "{text}"
        );
        let clicks = (0..30u16)
            .flat_map(|y| (0..100u16).map(move |x| (x, y)))
            .filter_map(|(x, y)| hits.at(x, y))
            .filter(|a| matches!(a, Action::Select(_)))
            .count();
        assert!(clicks > 0, "the method rows can be clicked");
    }

    fn render(w: u16, h: u16, s: &State) -> (String, HitMap) {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut hits = HitMap::default();
        let t = Theme::detect(&Env::default());
        term.draw(|f| draw(f, s, &t, &mut hits)).unwrap();
        let buf = term.backend().buffer().clone();
        let text = (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        (text, hits)
    }

    #[test]
    fn a_small_terminal_gets_only_the_size_message() {
        let (text, hits) = render(60, 20, &State::new((60, 20)));
        assert!(text.contains("at least 80x24"), "{text}");
        assert!(text.contains("now 60x20"), "{text}");
        assert!(!text.contains("Pipeline"), "nothing else is drawn: {text}");
        assert_eq!(hits.at(1, 0), None);
    }

    #[test]
    fn guided_install_waits_until_the_confirmation_fits_after_resize() {
        use crate::tui::tools_screen::tests::{app, both};

        let mut snap = both();
        snap.herdr.found = false;
        let mut chain = chain::model::ChainUi::new();
        chain.settle(&snap);
        let mut s = app(snap, None);
        s.chain = Some(chain);
        s.size = (79, 23);
        let before = s.clone();
        let enter = event::KeyEvent::new(event::KeyCode::Enter, event::KeyModifiers::NONE);
        let action = event_key(&mut s, enter).unwrap();
        assert_eq!(update(&mut s, action), Effect::None);
        assert_eq!(s, before);
        assert_eq!(update(&mut s, Action::ChainConfirm), Effect::None);
        assert_eq!(s, before);

        s.size = (80, 24);
        let action = event_key(&mut s, enter).unwrap();
        assert_eq!(update(&mut s, action), Effect::Install("herdr"));
    }

    #[test]
    fn a_typed_command_is_not_submitted_while_the_window_is_too_small() {
        use crate::tui::tools_screen::tests::{app, both};

        let mut chain = chain::model::ChainUi::new();
        chain.typing = Some(crate::tui::input::Input::new("make verify"));
        let mut s = app(both(), None);
        s.chain = Some(chain);
        s.size = (79, 23);
        let before = s.clone();
        let enter = event::KeyEvent::new(event::KeyCode::Enter, event::KeyModifiers::NONE);
        let action = event_key(&mut s, enter).unwrap();
        assert_eq!(update(&mut s, action), Effect::None);
        assert_eq!(s, before);

        s.size = (80, 24);
        let action = event_key(&mut s, enter).unwrap();
        update(&mut s, action);
        assert!(s.chain.as_ref().unwrap().typing.is_none());
    }

    /// A state after the first scan, with the app opened on a repository without an igris.toml.
    fn scanned(size: (u16, u16)) -> State {
        let mut s = State::new(size);
        s.repo = std::env::temp_dir().join("igris-mod-none");
        s.apply(detect_worker::Msg::Detected(Box::new(
            crate::check::view::tests::real(),
        )));
        s
    }

    fn row_of(text: &str, needle: &str) -> (u16, u16) {
        let (y, line) = text
            .lines()
            .enumerate()
            .find(|(_, l)| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle} not on screen:\n{text}"));
        (
            line[..line.find(needle).unwrap()].chars().count() as u16,
            y as u16,
        )
    }

    #[test]
    fn at_80x24_the_steps_are_a_strip_and_each_one_is_clickable() {
        let (text, hits) = render(80, 24, &scanned((80, 24)));
        for label in ["Scan", "Tools", "Pipeline", "Verify", "Review", "Test"] {
            assert!(text.contains(label), "{label}:\n{text}");
        }
        let (x, y) = row_of(&text, "Pipeline");
        assert_eq!(hits.at(x, y), Some(Action::Goto(Screen::Pipeline)));
        assert!(text.lines().all(|l| l.chars().count() <= 80));
    }

    #[test]
    fn digits_1_to_6_jump_to_the_screens() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut s = scanned((100, 30));
        verify_screen::clear_all(&mut s); // Review opens only after the checks
        for (digit, screen) in ['1', '2', '3', '4', '5', '6'].into_iter().zip(Screen::ALL) {
            let k = KeyEvent::new(KeyCode::Char(digit), KeyModifiers::NONE);
            assert_eq!(
                key_to_action(Context::List, k),
                Some(Action::Goto(screen)),
                "{digit}"
            );
            update(&mut s, Action::Goto(screen));
            assert_eq!(s.screen, screen, "{digit}");
        }
    }

    #[test]
    fn the_verify_screen_lists_each_chosen_tool_and_its_rows_are_clickable() {
        let mut s =
            crate::tui::tools_screen::tests::app(crate::tui::tools_screen::tests::both(), None);
        s.screen = Screen::Verify;
        let (text, hits) = render(100, 30, &s);
        for want in [
            "Verify · 3 tools",
            "Herdr",
            "Claude Code",
            "Codex",
            "Builder",
            "Reviewer",
            "not checked yet",
        ] {
            assert!(text.contains(want), "{want}:\n{text}");
        }
        let (x, y) = row_of(&text, "Codex");
        assert_eq!(hits.at(x, y), Some(Action::Select(2)));
        assert!(
            text.contains("5  Review") && text.contains("6  Test"),
            "{text}"
        );
    }

    #[test]
    fn clicking_locked_review_keeps_the_notice_when_a_check_finishes() {
        use crate::job::{JobEnd, JobId};
        use crate::tui::tools_screen::tests::{app, both};

        let mut s = app(both(), None);
        update(&mut s, Action::Goto(Screen::Verify));
        for id in std::mem::take(&mut s.verify.queue) {
            assert_eq!(connect::start_check(&mut s, id), Effect::Check(id));
        }

        let (_, hits) = render(100, 30, &s);
        let click_review = hits.at(9, 10).unwrap();
        assert_eq!(click_review, Action::Goto(Screen::Review));
        update(&mut s, click_review);
        assert_eq!(s.screen, Screen::Verify);

        let finish = |s: &mut State, id| {
            let index = crate::catalog::TOOLS
                .iter()
                .position(|t| t.id == id)
                .unwrap();
            s.apply(detect_worker::Msg::Job(
                JobId(index as u32),
                JobEnd {
                    code: Some(0),
                    tail: vec![],
                    timed_out: false,
                    started: true,
                },
            ));
        };
        finish(&mut s, "herdr");
        let (text, _) = render(100, 30, &s);
        assert!(text.contains("Herdr answered in"), "{text}");
        assert!(
            text.contains("Review is locked until these pass or are skipped (key 4, Verify): Claude Code, Codex"),
            "{text}"
        );

        finish(&mut s, "claude");
        finish(&mut s, "codex");
        let (text, _) = render(100, 30, &s);
        assert!(!text.contains("Review is locked"), "{text}");
        update(&mut s, click_review);
        assert_eq!(s.screen, Screen::Review);
    }

    #[test]
    fn at_100x24_the_six_steps_and_the_progress_all_fit_in_the_rail() {
        let (text, _) = render(100, 24, &scanned((100, 24)));
        for want in [
            "1  Scan",
            "2  Tools",
            "3  Pipeline",
            "4  Verify",
            "5  Review",
            "6  Test",
            "Setup",
            "1/6",
        ] {
            assert!(text.contains(want), "{want}:\n{text}");
        }
    }

    #[test]
    fn at_100x30_the_steps_are_a_rail_beside_the_panel() {
        let (text, hits) = render(100, 30, &scanned((100, 30)));
        let (x, y) = row_of(&text, "5  Review");
        assert!(x < 22, "the rail is on the left: {x}");
        assert_eq!(hits.at(x, y), Some(Action::Goto(Screen::Review)));
        assert!(
            text.contains("╭") && text.contains(" Scan "),
            "the panel is framed and titled:\n{text}"
        );
        assert!(text.contains("Runs on your machine"), "{text}");
    }

    #[test]
    fn the_next_step_and_the_key_hints_are_on_screen_and_clickable() {
        let mut s = scanned((100, 30));
        let (text, _) = render(100, 30, &s);
        assert!(text.contains("▶ Next  Choose your assistant"), "{text}");
        s.tools.assistant = crate::tui::tools_screen::AssistantChoice::CliOnly;
        let (text, hits) = render(100, 30, &s);
        assert!(text.contains("▶ Next  Set the check command"), "{text}");
        let last = text.lines().last().unwrap();
        assert!(last.contains("q quit") && last.contains("? help"), "{last}");
        let (col, _) = row_of(&text, "? help");
        assert_eq!(hits.at(col, 29), Some(Action::Help));
    }

    #[test]
    fn before_the_first_scan_the_screen_is_the_centred_hero_with_key_hints() {
        let mut s = State::new((100, 30));
        s.scan = Some((2, 6, "agents"));
        let (text, hits) = render(100, 30, &s);
        assert!(
            text.contains("Scanning this machine · agents") && !text.contains("╭"),
            "{text}"
        );
        let (col, _) = row_of(&text, "q quit");
        assert_eq!(
            hits.at(col, 29),
            Some(Action::Quit),
            "the hints work during the scan"
        );
        s.screen = Screen::Pipeline;
        let (text, _) = render(100, 30, &s);
        assert!(
            text.contains("╭") && !text.contains("Scanning this machine"),
            "other screens use the work layout"
        );
    }

    #[test]
    fn help_is_a_box_that_closes_when_you_click_outside_it() {
        let mut s = scanned((100, 30));
        update(&mut s, Action::Help);
        let (text, hits) = render(100, 30, &s);
        assert!(
            text.contains("How setup works") && text.contains("Keys"),
            "{text}"
        );
        assert_eq!(hits.at(0, 0), Some(Action::Cancel), "outside");
        assert_eq!(hits.at(50, 15), Some(Action::Stay), "inside");
        let (x, y) = row_of(&text, "Pipeline");
        assert_ne!(
            hits.at(x, y),
            Some(Action::Goto(Screen::Pipeline)),
            "the steps are not clickable behind it"
        );
    }

    #[test]
    fn help_filter_shows_matching_keys_at_80x24_after_edit() {
        let mut s = scanned((80, 24));
        update(&mut s, Action::Help);
        s.cursor = 10;
        for c in "quit".chars() {
            state::type_key(
                &mut s,
                event::KeyEvent::new(event::KeyCode::Char(c), event::KeyModifiers::NONE),
            );
        }
        assert_eq!(s.cursor, 0);
        let (text, _) = render(80, 24, &s);
        assert!(text.contains("Keys (type to filter:"), "{text}");
        assert!(text.contains("Ctrl+C") && text.contains("Quit"), "{text}");
        assert!(
            !text.contains("How setup works") && !text.contains("Words used in setup"),
            "{text}"
        );
    }

    #[test]
    fn truecolor_paints_black_and_lavender_text_under_everything_and_other_depths_keep_the_terminals()
     {
        let corner = |depth| {
            let t = Theme {
                depth,
                glyphs: theme::Glyphs::Unicode,
                motion: false,
            };
            let s = scanned((100, 30));
            let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
            let mut hits = HitMap::default();
            term.draw(|f| draw(f, &s, &t, &mut hits)).unwrap();
            let c = term.backend().buffer()[(99, 29)].clone();
            (c.bg, c.fg)
        };
        assert_eq!(
            corner(theme::ColorDepth::True),
            (
                ratatui::style::Color::Rgb(0, 0, 0),
                ratatui::style::Color::Rgb(0xe6, 0xe1, 0xf2)
            )
        );
        for d in [theme::ColorDepth::Ansi16, theme::ColorDepth::None] {
            assert_eq!(
                corner(d),
                (ratatui::style::Color::Reset, ratatui::style::Color::Reset),
                "{d:?}"
            );
        }
    }

    #[test]
    fn hover_tints_the_item_under_the_pointer_and_never_a_backdrop() {
        let t = Theme {
            depth: theme::ColorDepth::True,
            glyphs: theme::Glyphs::Unicode,
            motion: false,
        };
        let bg = |s: &State, x: u16, y: u16| {
            let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
            let mut hits = HitMap::default();
            term.draw(|f| draw(f, s, &t, &mut hits)).unwrap();
            term.backend().buffer()[(x, y)].bg
        };
        let mut s = scanned((100, 30));
        let (text, _) = render(100, 30, &s);
        let (x, y) = row_of(&text, "5  Review");
        assert_eq!(
            bg(&s, x, y),
            ratatui::style::Color::Rgb(0, 0, 0),
            "no pointer, no tint: the black backdrop"
        );
        s.hover = Some((x, y));
        assert_eq!(bg(&s, x, y), ratatui::style::Color::Rgb(0x1a, 0x15, 0x27));
        update(&mut s, Action::Help);
        s.hover = Some((0, 0)); // over the backdrop of the help overlay
        assert_eq!(
            bg(&s, 0, 0),
            ratatui::style::Color::Rgb(0, 0, 0),
            "a backdrop never highlights"
        );
    }

    #[test]
    fn resizing_across_the_rail_width_keeps_the_screen_and_the_open_overlay() {
        let mut s = scanned((100, 30));
        update(&mut s, Action::Goto(Screen::Pipeline));
        update(&mut s, Action::Help);
        let (wide, _) = render(100, 30, &s);
        let (narrow, _) = render(90, 30, &s);
        assert!(wide.contains("How setup works") && narrow.contains("How setup works"));
        assert_eq!(
            (s.screen, s.overlay.clone()),
            (Screen::Pipeline, Some(Overlay::Help))
        );
        for (w, h) in [(80, 24), (79, 23), (99, 29), (100, 30), (101, 31)] {
            let (text, _) = render(w, h, &s);
            assert!(
                text.lines().all(|l| l.chars().count() <= w as usize),
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn the_help_wraps_a_long_line_instead_of_cutting_it() {
        let mut s = scanned((110, 80));
        update(&mut s, Action::Help);
        let (text, _) = render(110, 80, &s);
        for end in ["task text off your machine.", "your repository files."] {
            assert!(text.contains(end), "{end:?} is cut:\n{text}");
        }
    }

    #[test]
    fn a_long_fix_detail_never_moves_a_fix_off_its_click_target() {
        let mut s = scanned((100, 30));
        s.overlay = Some(Overlay::Fix(state::FixDialog {
            title: "Fix".into(),
            detail: "a long detail with a path ".repeat(8),
            fixes: vec![
                fix::Fix::Docs("https://first"),
                fix::Fix::Docs("https://second"),
            ],
        }));
        let (text, hits) = render(100, 30, &s);
        let row = text
            .lines()
            .position(|l| l.contains("Docs: https://second"))
            .unwrap() as u16;
        let line = text.lines().nth(row as usize).unwrap();
        let col = line[..line.find("Docs").unwrap()].chars().count() as u16;
        assert_eq!(hits.at(col, row), Some(Action::Select(1)), "\n{text}");
    }

    #[test]
    fn the_palette_lists_actions_and_marks_the_chosen_row() {
        let mut s = scanned((100, 30));
        update(&mut s, Action::Palette);
        let (text, _) = render(100, 30, &s);
        assert!(
            text.contains("> _") && text.contains("> Go to Scan"),
            "{text}"
        );
    }

    /// Names and values come from other programs (model servers, `claude auth status`, a hand-edited
    /// igris.toml). A terminal escape sequence in one must never reach the terminal as an escape.
    #[test]
    fn escape_sequences_in_outside_text_never_reach_the_screen() {
        use crate::check::view::tests::real;
        let evil = "x\x1b]52;c;aGk=\x07\x1b[2Jy";
        let mut snap = real();
        snap.local_llm[0].name = evil.into();
        snap.local_llm[0].up = true;
        snap.local_llm[0].models = vec![evil.into()];
        snap.hermes.found = true;
        snap.hermes.provider = Some(evil.into());
        snap.agents[0].kind = evil.into();
        let mut s = State::new((100, 30));
        s.repo = std::env::temp_dir().join("igris-evil-none");
        s.apply(detect_worker::Msg::Detected(Box::new(snap)));
        s.pipeline.form.as_mut().unwrap().command = input::Input::new(evil);
        s.toast = Some(evil.into());
        let mut screens = vec![];
        for screen in Screen::ALL {
            s.screen = screen;
            screens.push(s.clone());
        }
        // The Check screen with every group open, and with a fix dialog on each row.
        let mut open = s.clone();
        open.screen = Screen::Check;
        open.check.open = vec![true; open.check.open.len()];
        screens.push(open.clone());
        for i in 0..open.check.items().len() {
            let mut d = open.clone();
            d.check.sel = i;
            update(&mut d, Action::Activate);
            screens.push(d);
        }
        let mut shown = String::new();
        for st in screens {
            let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
            let mut hits = HitMap::default();
            let t = Theme::detect(&Env::default());
            term.draw(|f| draw(f, &st, &t, &mut hits)).unwrap();
            let buf = term.backend().buffer().clone();
            for y in 0..30u16 {
                for x in 0..100u16 {
                    let sym = buf[(x, y)].symbol();
                    shown.push_str(sym);
                    assert!(
                        !sym.chars().any(char::is_control),
                        "{:?} on {:?} at {x},{y}",
                        sym,
                        st.screen
                    );
                }
            }
        }
        // The text was drawn (it is not simply missing), minus its control characters.
        assert!(
            shown.contains("52;c;aGk="),
            "hostile text was not rendered at all"
        );
    }

    #[test]
    fn the_next_row_and_the_hints_stay_inside_the_window_on_every_screen_at_80x24() {
        let mut s = scanned((80, 24));
        s.toast = Some("A long message ".repeat(12));
        s.blocker =
            Some("log in to a coding agent with a very long name (Enter on the row) ".repeat(4));
        for screen in Screen::ALL {
            s.screen = screen;
            let (text, _) = render(80, 24, &s);
            let rows: Vec<&str> = text.lines().collect();
            for y in [21usize, 22, 23] {
                let row = rows[y];
                assert!(
                    row.ends_with(' ') && row.chars().nth(79) == Some(' '),
                    "{screen:?} row {y} touches the edge: {row:?}"
                );
                assert!(row.starts_with(' '), "{screen:?} row {y}: {row:?}");
            }
            assert!(
                rows[22].trim_end().ends_with('…'),
                "{screen:?}: a long Next sentence is shortened: {:?}",
                rows[22]
            );
        }
    }

    #[test]
    fn started_in_a_subfolder_the_app_works_on_the_repository_top() {
        let d = std::env::temp_dir().join(format!("igris-top-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let sub = d.join("a/b");
        std::fs::create_dir_all(&sub).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&d)
                .status()
                .unwrap()
                .success()
        );
        let top = resolve_repo(&sub);
        assert_eq!(
            top.canonicalize().unwrap(),
            d.canonicalize().unwrap(),
            "the config goes where `igris run` and `doctor` look for it"
        );
        if let Some(plain) = igris_core::testdir::outside_a_repository("top-plain") {
            assert_eq!(
                resolve_repo(&plain),
                plain,
                "outside a repository nothing changes"
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod home_slice_tests {
    use super::*;

    #[test]
    fn home_starts_with_empty_state_and_navigation() {
        let tmp_home =
            std::env::temp_dir().join(format!("igris-empty-home-{}", std::process::id()));
        std::fs::create_dir_all(&tmp_home).unwrap();
        let mut s = State::new((80, 24));
        s.home_view = home::HomeUi::load(&tmp_home, &s.repo);
        s.screen = Screen::Home;
        assert_eq!(s.screen, Screen::Home);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|f| draw(f, &s, &Theme::detect(&Env::default()), &mut hits))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..24)
            .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        assert!(rows.join("\n").contains("No tasks yet. Start one with:"));
        assert!(rows[23].contains("quit"));
        update(&mut s, Action::Goto(Screen::Tools));
        assert_eq!(s.screen, Screen::Tools);
        std::fs::remove_dir_all(tmp_home).unwrap();
    }

    #[test]
    fn home_option_opens_home_and_keeps_dashboard_keys() {
        let opts = Opts {
            repo: ".".into(),
            no_mouse: true,
            home: true,
        };
        let tmp_home =
            std::env::temp_dir().join(format!("igris-option-home-{}", std::process::id()));
        std::fs::create_dir_all(&tmp_home).unwrap();
        let mut s = initial_state_for_home((80, 24), &opts, &tmp_home);
        std::fs::remove_dir_all(tmp_home).unwrap();
        assert_eq!(s.screen, Screen::Home);
        assert!(s.chain.is_none());
        for (key, screen) in ['1', '2', '3', '4', '6'].into_iter().zip([
            Screen::Check,
            Screen::Tools,
            Screen::Pipeline,
            Screen::Verify,
            Screen::Test,
        ]) {
            let action = key_to_action(
                Context::List,
                event::KeyEvent::new(event::KeyCode::Char(key), event::KeyModifiers::NONE),
            )
            .unwrap();
            update(&mut s, action);
            assert_eq!(s.screen, screen);
        }
        assert_eq!(
            key_to_action(
                Context::List,
                event::KeyEvent::new(event::KeyCode::Char('5'), event::KeyModifiers::NONE)
            ),
            Some(Action::Goto(Screen::Review))
        );
    }

    #[test]
    fn home_key_respects_modal_and_active_chain() {
        let key = event::KeyEvent::new(event::KeyCode::Char('0'), event::KeyModifiers::NONE);
        let mut s = State::new((80, 24));
        s.overlay = Some(state::Overlay::Fix(state::FixDialog {
            title: String::new(),
            detail: String::new(),
            fixes: vec![],
        }));
        let action = event_key(&mut s, key).unwrap();
        update(&mut s, action);
        assert_eq!(s.screen, Screen::Check);
        s.overlay = None;
        let mut c = chain::model::ChainUi::new();
        c.step = chain::model::Step::Connect;
        s.chain = Some(c);
        let connection = connect::Connect {
            tool: "codex",
            step: connect::Step::Storing,
            cursor: 0,
        };
        s.tools.storing = Some(connection.clone());
        s.overlay = Some(state::Overlay::Connect(connection));
        if let Some(action) = event_key(&mut s, key) {
            update(&mut s, action);
        }
        assert!(s.chain.is_some());
        assert_eq!(s.screen, Screen::Check);
        s.overlay = None;
        update(&mut s, Action::Goto(Screen::Home));
        assert!(s.chain.is_some());
        assert_eq!(s.screen, Screen::Check);
    }

    #[test]
    fn enter_on_done_opens_home() {
        let tmp_home = std::env::temp_dir().join(format!("igris-done-home-{}", std::process::id()));
        std::fs::create_dir_all(&tmp_home).unwrap();
        let mut s = State::new((80, 24));
        s.task_home = Some(tmp_home.clone());
        let mut c = chain::model::ChainUi::new();
        c.step = chain::model::Step::End;
        assert!(
            c.done_lines()
                .iter()
                .any(|l| l.contains("Enter") && l.contains("Home"))
        );
        s.chain = Some(c);
        let key = event::KeyEvent::new(event::KeyCode::Enter, event::KeyModifiers::NONE);
        let action = event_key(&mut s, key).unwrap();
        update(&mut s, action);
        assert_eq!(s.screen, Screen::Home);
        assert!(s.chain.is_none());
        std::fs::remove_dir_all(tmp_home).unwrap();
    }
}

#[cfg(test)]
mod task_box_tests {
    use super::*;
    #[test]
    fn regression_run_id_suffix_includes_process_identity() {
        let id = new_run_id();
        let suffix = id.rsplit('-').next().unwrap();
        assert!(
            suffix.starts_with(&format!("{:08x}", std::process::id())),
            "{id}"
        );
        let suffix = |id: String| id.rsplit('-').next().unwrap().to_owned();
        assert_ne!(
            suffix(run_id_parts(1, 2, 3, 4)),
            suffix(run_id_parts(1, 2, 5, 4))
        );
        assert_ne!(
            suffix(run_id_parts(1, 2, 3, 4)),
            suffix(run_id_parts(1, 2, 3, 5))
        );
    }

    /// Herdr takes agent names of at most 32 characters and `ib-` + the suffix names the builder.
    #[test]
    fn regression_run_id_suffix_fits_a_herdr_agent_name() {
        let id = run_id_parts(u64::MAX, u32::MAX, u32::MAX, u64::from(u32::MAX));
        let suffix = id.rsplit('-').next().unwrap();
        assert!(suffix.len() <= 29, "{id}");
    }

    #[test]
    fn regression_submit_discloses_jev() {
        let repo = std::env::temp_dir().join(format!("igris-jev-home-{}", std::process::id()));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join("igris.toml"),
            "[decision]\nbackend = \"jev\"\n[checks]\ncommand = \"true\"\n",
        )
        .unwrap();
        let mut s = State::new((80, 24));
        s.repo = repo.clone();
        s.screen = Screen::Home;
        s.home_view.input = input::Input::new("task");
        assert_eq!(
            update(&mut s, Action::SubmitTask),
            Effect::SubmitTask("task".into())
        );
        assert_eq!(s.home_view.notice.as_deref(), Some(igris_core::jev::NOTICE));
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn generated_run_ids_are_distinct_and_valid() {
        let first = new_run_id();
        let second = new_run_id();
        assert_ne!(first, second);
        assert!(igris_core::orchestrate::valid_id(&first));
        assert!(igris_core::orchestrate::valid_id(&second));
    }

    fn key(c: event::KeyCode) -> event::KeyEvent {
        event::KeyEvent::new(c, event::KeyModifiers::NONE)
    }
    #[test]
    fn task_input_routes_keys_paste_and_validates() {
        let mut s = State::new((80, 24));
        s.screen = Screen::Home;
        event_key(&mut s, key(event::KeyCode::Char('n')));
        for c in "q123".chars() {
            assert_eq!(event_key(&mut s, key(event::KeyCode::Char(c))), None);
        }
        let mut text = "\n\x1b[31mhello\0".to_owned();
        route_paste(&mut s, &mut text);
        assert_eq!(s.home_view.input.value(), "q123\n\x1b[31mhello\0");
        let action = event_key(&mut s, key(event::KeyCode::Enter)).unwrap();
        assert_eq!(update(&mut s, action), Effect::None);
        assert!(s.home_view.notice.as_ref().unwrap().contains("NUL"));
        event_key(&mut s, key(event::KeyCode::Esc));
        assert!(!s.home_view.focused);
    }
    #[test]
    fn home_footer_reflects_task_focus_at_minimum_size() {
        let mut s = State::new((80, 24));
        s.screen = Screen::Home;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        for focused in [false, true] {
            s.home_view.focused = focused;
            let mut hits = HitMap::default();
            terminal
                .draw(|f| draw(f, &s, &Theme::detect(&Env::default()), &mut hits))
                .unwrap();
            let buf = terminal.backend().buffer();
            let row: String = (0..80).map(|x| buf[(x, 23)].symbol()).collect();
            if focused {
                assert!(row.contains("Enter start task   Esc leave"), "{row}");
                assert!(!row.contains("q quit"), "{row}");
            } else {
                assert!(
                    row.contains("n new task") && row.contains("q quit"),
                    "{row}"
                );
            }
        }
    }

    #[test]
    fn clicking_task_input_focuses_without_submitting() {
        let mut s = State::new((80, 24));
        s.screen = Screen::Home;
        s.home_view.input = input::Input::new("keep me");
        assert_eq!(update(&mut s, Action::FocusTask), Effect::None);
        assert!(s.home_view.focused);
        assert_eq!(s.home_view.input.value(), "keep me");
        assert_eq!(
            update(&mut s, Action::SubmitTask),
            Effect::SubmitTask("keep me".into())
        );
    }

    #[test]
    fn home_task_box_is_visible_and_clickable_at_minimum_size() {
        let mut s = State::new((80, 24));
        s.screen = Screen::Home;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|f| draw(f, &s, &Theme::detect(&Env::default()), &mut hits))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..24)
            .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let y = rows.iter().position(|r| r.contains("Submit")).unwrap();
        let x = rows[y].find("Submit").unwrap();
        assert_eq!(hits.at(x as u16, y as u16), Some(Action::SubmitTask));
    }
}
