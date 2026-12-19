//! Terminal setup and restore. IGris does each step itself, rather than `ratatui::try_init()`,
//! because that returns with raw mode still on when entering the alternate screen fails.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    RawMode,
    AltScreen,
    BracketedPaste,
    Mouse,
    HideCursor,
    /// The kitty keyboard protocol's "disambiguate" flag, so Shift+Enter isn't Enter; only for
    /// a terminal that says it has it. After the alternate screen: kitty keeps a stack per screen.
    Keys,
}

/// In setup order; restore runs them backwards.
pub const STEPS: [Step; 6] = [
    Step::RawMode,
    Step::AltScreen,
    Step::BracketedPaste,
    Step::Mouse,
    Step::HideCursor,
    Step::Keys,
];

/// Whether `Keys` pushed the flags: the panic hook's restore pops only what was pushed, once.
static KEYS_PUSHED: AtomicBool = AtomicBool::new(false);

pub trait Ops {
    fn apply(&mut self, s: Step) -> io::Result<()>;
    fn undo(&mut self, s: Step) -> io::Result<()>;
}

/// The real terminal, written through `W` (stdout).
pub struct Real<W: Write>(pub W);

impl<W: Write> Ops for Real<W> {
    fn apply(&mut self, s: Step) -> io::Result<()> {
        match s {
            Step::RawMode => enable_raw_mode(),
            Step::AltScreen => execute!(self.0, EnterAlternateScreen),
            Step::BracketedPaste => execute!(self.0, EnableBracketedPaste),
            Step::Mouse => execute!(self.0, EnableMouseCapture),
            Step::HideCursor => execute!(self.0, Hide),
            Step::Keys => {
                // A terminal that doesn't answer the query gets nothing new.
                if supports_keyboard_enhancement().unwrap_or(false) {
                    execute!(
                        self.0,
                        PushKeyboardEnhancementFlags(
                            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        )
                    )?;
                    KEYS_PUSHED.store(true, Ordering::SeqCst);
                }
                Ok(())
            }
        }
    }

    fn undo(&mut self, s: Step) -> io::Result<()> {
        match s {
            Step::RawMode => disable_raw_mode(),
            Step::AltScreen => execute!(self.0, LeaveAlternateScreen),
            Step::BracketedPaste => execute!(self.0, DisableBracketedPaste),
            Step::Mouse => execute!(self.0, DisableMouseCapture),
            Step::HideCursor => execute!(self.0, Show),
            Step::Keys if KEYS_PUSHED.swap(false, Ordering::SeqCst) => {
                execute!(self.0, PopKeyboardEnhancementFlags)
            }
            Step::Keys => Ok(()),
        }
    }
}

/// Runs every step; if one fails, undoes the ones already done, newest first.
pub fn setup(t: &mut impl Ops) -> io::Result<()> {
    for (i, s) in STEPS.iter().enumerate() {
        if let Err(e) = t.apply(*s) {
            STEPS[..i].iter().rev().for_each(|d| drop(t.undo(*d)));
            return Err(e);
        }
    }
    Ok(())
}

/// Undoes every step, newest first. Errors are ignored: a restore must never panic.
pub fn restore(t: &mut impl Ops) {
    STEPS.iter().rev().for_each(|s| drop(t.undo(*s)));
}

/// Restores the terminal before the previous hook prints the panic, so the message is readable.
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore(&mut Real(io::stdout()));
        prev(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records calls; `apply` of `fail` fails.
    struct Fake {
        fail: Step,
        log: Vec<(&'static str, Step)>,
    }

    impl Ops for Fake {
        fn apply(&mut self, s: Step) -> io::Result<()> {
            self.log.push(("apply", s));
            if s == self.fail {
                return Err(io::Error::other("no"));
            }
            Ok(())
        }
        fn undo(&mut self, s: Step) -> io::Result<()> {
            self.log.push(("undo", s));
            Err(io::Error::other("undo errors are ignored"))
        }
    }

    #[test]
    fn a_failed_step_undoes_exactly_the_steps_before_it_newest_first() {
        for (i, fail) in STEPS.iter().enumerate() {
            let mut t = Fake {
                fail: *fail,
                log: vec![],
            };
            assert!(setup(&mut t).is_err(), "{fail:?}");
            let mut want: Vec<_> = STEPS[..=i].iter().map(|s| ("apply", *s)).collect();
            want.extend(STEPS[..i].iter().rev().map(|s| ("undo", *s)));
            assert_eq!(t.log, want, "{fail:?}");
        }
    }

    #[test]
    fn restore_undoes_every_step_newest_first_despite_errors() {
        let mut t = Fake {
            fail: Step::RawMode,
            log: vec![],
        };
        restore(&mut t);
        let want: Vec<_> = STEPS.iter().rev().map(|s| ("undo", *s)).collect();
        assert_eq!(t.log, want);
    }
}
