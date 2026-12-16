//! Output rules: sentences for people, colour only on a colour terminal and always paired
//! with a glyph and a word, errors as what / why / fix, one final word per run.

use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::time::Instant;

use igris_contracts::Problem;

fn colour(stream_is_tty: bool) -> bool {
    stream_is_tty && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

fn paint(text: &str, code: &str, on: bool) -> String {
    if on {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

pub enum Word {
    Worked,
    Failed,
    Interrupted,
}

/// Prints the run's last word and returns its exit code (0, 1, 130).
pub fn finish(word: Word) -> ExitCode {
    let on = colour(std::io::stdout().is_terminal());
    let (text, code, exit) = match word {
        Word::Worked => ("✓ worked", "32", 0),
        Word::Failed => ("✗ failed", "31", 1),
        Word::Interrupted => ("! interrupted", "33", 130),
    };
    println!("{}", paint(text, code, on));
    ExitCode::from(exit)
}

pub fn problem(p: &Problem) {
    let on = colour(std::io::stderr().is_terminal());
    eprintln!("{} {}", paint("✗", "31", on), p.what);
    eprintln!("  Why: {}", p.why);
    eprintln!("  Fix: {}", p.fix);
}

pub fn problem_of(
    what: impl Into<String>,
    why: impl Into<String>,
    fix: impl Into<String>,
) -> Problem {
    Problem {
        what: what.into(),
        why: why.into(),
        fix: fix.into(),
    }
}

/// `[n/m] label…`, then ` done (1.2 s)` on the same line when the step ends.
pub struct Steps {
    total: u8,
    open: Option<Instant>,
}

impl Steps {
    pub fn new(total: u8) -> Steps {
        Steps { total, open: None }
    }

    pub fn start(&mut self, n: u8, label: &str) {
        self.end();
        print!("[{n}/{}] {label}…", self.total);
        let _ = std::io::stdout().flush();
        self.open = Some(Instant::now());
    }

    pub fn end(&mut self) {
        if let Some(t) = self.open.take() {
            println!(" done ({:.1} s)", t.elapsed().as_secs_f64());
        }
    }

    /// Ends an open step without "done".
    pub fn cut(&mut self) {
        if self.open.take().is_some() {
            println!();
        }
    }
}
