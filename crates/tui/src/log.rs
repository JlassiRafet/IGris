//! A task's live log, built from its events. Every agent or repo string goes through
//! `igris_core::text::clean`, the one sanitizer, before it is stored.

use igris_contracts::{
    AgentEvent, CheckState, TaskEvent, TaskState, TaskSummary, ToolKind, TurnOutcome,
};
use igris_core::text::clean;

use crate::view::{overall_words, words};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    You,
    Agent,
    /// IGris's own steps: states, checks, the report.
    Igris,
    /// One dim line: a tool use, a file change, a note.
    Detail,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub who: Who,
    /// The first line of a block carries the name.
    pub first: bool,
    pub text: String,
}

#[derive(Default)]
pub struct Log {
    pub entries: Vec<Entry>,
    /// The last event shown; an event at or below it is a repeat and is skipped.
    pub last_seq: u64,
    /// The first entry shown when scrolled up; `None` follows the end.
    pub top: Option<usize>,
    /// Whether this tab has asked the core for the task's events.
    pub subscribed: bool,
    /// The last agent line is still being streamed.
    open: bool,
    /// The entry of the Ready step: a task reaches Ready once.
    ready: Option<usize>,
}

impl Log {
    pub fn event(&mut self, seq: u64, ev: &TaskEvent) {
        if seq <= self.last_seq {
            return;
        }
        self.last_seq = seq;
        match ev {
            TaskEvent::Agent(AgentEvent::Text { delta }) => return self.text(delta),
            TaskEvent::Agent(a) => self.agent(a),
            TaskEvent::State(s) => {
                if *s == TaskState::Ready {
                    self.ready = Some(self.entries.len());
                }
                self.igris(format!("── {} ──", words(*s, None)));
            }
            TaskEvent::Criteria(items) => {
                self.igris(format!("── criteria ── {}", items.len()));
                for (i, c) in items.iter().enumerate() {
                    self.detail(format!("{} {}", i + 1, clean(&c.text)));
                }
            }
            TaskEvent::Check { phase, result } => {
                let state = match result.state {
                    CheckState::Passed => "✓ passed",
                    CheckState::Failed => "✗ failed",
                    CheckState::FailedBefore => "✗ failed before too",
                    CheckState::CouldntRun => "couldn't run",
                    CheckState::NotAvailable => "not available",
                };
                self.igris(format!(
                    "── {} ── {}  {state}",
                    clean(phase),
                    clean(&result.check.command)
                ));
            }
            TaskEvent::Report(r) => {
                self.igris(format!("── report ── {}", overall_words(r.overall)));
                for line in r.summary.lines() {
                    self.detail(clean(line));
                }
            }
            TaskEvent::Progress { step, of, label } => {
                self.igris(format!("── {} ({step}/{of}) ──", clean(label)));
            }
            TaskEvent::Note(n) => {
                for line in n.lines() {
                    self.detail(clean(line));
                }
            }
        }
        self.open = false;
    }

    /// Words the Ready step as the row does, from the task's latest summary, whichever of the
    /// two arrives first.
    pub fn ready_as(&mut self, s: &TaskSummary) {
        if let Some(e) = self.ready.and_then(|i| self.entries.get_mut(i)) {
            e.text = match (&s.parent, &s.final_commit) {
                (Some(_), _) => "── done · back to its parent ──",
                // The land or drop is the next line; this one no longer asks for it.
                _ if matches!(s.state, TaskState::Landed | TaskState::Dropped) => {
                    "── review prepared ──"
                }
                (None, Some(_)) => "── ready to land ──",
                (None, None) => "── ready · nothing to land ──",
            }
            .into();
        }
    }

    /// Your own message, shown as sent.
    pub fn you(&mut self, text: &str) {
        for (i, line) in text.split('\n').enumerate() {
            self.push(Who::You, i == 0, clean(line));
        }
        self.open = false;
    }

    fn agent(&mut self, a: &AgentEvent) {
        match a {
            AgentEvent::Thought { .. } => self.detail("+ 1 thought".into()),
            AgentEvent::ToolUse {
                kind,
                title,
                detail,
            } => {
                let verb = match kind {
                    ToolKind::Read => "read",
                    ToolKind::Edit => "edit",
                    ToolKind::Delete => "delete",
                    ToolKind::Move => "move",
                    ToolKind::Search => "search",
                    ToolKind::Execute => "run",
                    ToolKind::Fetch => "fetch",
                    ToolKind::Other => "use",
                };
                let what = if detail.is_empty() { title } else { detail };
                self.detail(format!("· {verb}  {}", clean(what)));
            }
            AgentEvent::FileChange {
                path,
                added,
                removed,
            } => self.detail(format!(
                "· changed {}  +{added} −{removed}",
                clean(&path.display().to_string())
            )),
            AgentEvent::TurnEnded { outcome } => self.detail(match outcome {
                TurnOutcome::Completed => "· turn done".into(),
                TurnOutcome::Interrupted => "· turn interrupted".into(),
                TurnOutcome::Failed { message } => format!("· turn failed: {}", clean(message)),
            }),
            AgentEvent::Exited { code } => self.detail(match code {
                Some(c) => format!("· agent exited ({c})"),
                None => "· agent exited".into(),
            }),
            // Start, usage and permission requests show elsewhere (task line, cards).
            AgentEvent::Started { .. }
            | AgentEvent::Usage { .. }
            | AgentEvent::Permission(_)
            // The core's own notes say which child task it is.
            | AgentEvent::Delegate { .. }
            | AgentEvent::AwaitChild { .. }
            | AgentEvent::Text { .. } => {}
        }
    }

    /// Streamed text: a delta continues the open line until a newline ends it.
    fn text(&mut self, delta: &str) {
        for (i, part) in delta.split('\n').enumerate() {
            if i > 0 {
                self.open = false;
            }
            if part.is_empty() {
                continue;
            }
            if self.open {
                if let Some(e) = self.entries.last_mut() {
                    e.text.push_str(&clean(part));
                }
            } else {
                let first = self.entries.last().is_none_or(|e| e.who != Who::Agent);
                self.push(Who::Agent, first, clean(part));
                self.open = true;
            }
        }
    }

    fn igris(&mut self, text: String) {
        self.push(Who::Igris, true, text);
    }

    fn detail(&mut self, text: String) {
        self.push(Who::Detail, true, text);
    }

    fn push(&mut self, who: Who, first: bool, text: String) {
        self.entries.push(Entry { who, first, text });
    }

    /// Moves the view by `by` entries (up is negative); reaching the end follows it again.
    pub fn scroll(&mut self, by: isize, page: usize) {
        let last_top = self.entries.len().saturating_sub(page);
        let at = self.top.unwrap_or(last_top) as isize;
        let to = (at + by).clamp(0, last_top as isize) as usize;
        self.top = (to < last_top).then_some(to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(delta: &str) -> TaskEvent {
        TaskEvent::Agent(AgentEvent::Text {
            delta: delta.into(),
        })
    }

    fn lines(l: &Log) -> Vec<(Who, bool, &str)> {
        l.entries
            .iter()
            .map(|e| (e.who, e.first, e.text.as_str()))
            .collect()
    }

    #[test]
    fn streamed_text_joins_until_a_newline() {
        let mut l = Log::default();
        l.event(1, &text("I'll look"));
        l.event(2, &text(" at it.\nThen"));
        l.event(3, &text(" fix it.\n"));
        l.event(4, &TaskEvent::Note("checked".into()));
        l.event(5, &text("Done."));
        assert_eq!(
            lines(&l),
            [
                (Who::Agent, true, "I'll look at it."),
                (Who::Agent, false, "Then fix it."),
                (Who::Detail, true, "checked"),
                (Who::Agent, true, "Done."),
            ]
        );
    }

    #[test]
    fn a_repeated_event_is_shown_once() {
        let mut l = Log::default();
        l.event(1, &text("a\n"));
        l.event(2, &text("b\n"));
        l.event(1, &text("a\n"));
        l.event(2, &text("b\n"));
        l.event(3, &text("c\n"));
        let t: Vec<_> = l.entries.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(t, ["a", "b", "c"]);
    }

    #[test]
    fn controls_in_agent_text_are_shown_escaped() {
        let mut l = Log::default();
        l.event(
            1,
            &text("red \x1b[31mX \x1b]0;title\x07 c1 \u{9b}2J bidi \u{202e}abc\n"),
        );
        let t = &l.entries[0].text;
        for raw in ['\x1b', '\x07', '\u{9b}', '\u{202e}'] {
            assert!(!t.contains(raw), "{t:?}");
        }
        assert!(t.contains("\\u{1b}[31m") && t.contains("\\u{202e}"), "{t}");
    }

    #[test]
    fn scrolling_up_stops_following_and_reaching_the_end_follows_again() {
        let mut l = Log::default();
        for i in 1..=30 {
            l.event(i, &text(&format!("line {i}\n")));
        }
        l.scroll(-5, 10);
        assert_eq!(l.top, Some(15));
        l.event(31, &text("line 31\n"));
        assert_eq!(l.top, Some(15), "new lines don't move a scrolled view");
        l.scroll(100, 10);
        assert_eq!(l.top, None, "back at the end, it follows again");
        l.scroll(-100, 10);
        assert_eq!(l.top, Some(0));
    }
}
