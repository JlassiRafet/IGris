//! Output rules: sentences for people, colour only on a colour terminal and always paired
//! with a glyph, errors as what / why / fix.

use std::io::IsTerminal;

use igris_contracts::Problem;

pub fn colour(stream_is_tty: bool) -> bool {
    stream_is_tty && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

pub fn paint(text: &str, code: &str, on: bool) -> String {
    if on {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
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
