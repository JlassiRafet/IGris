//! A single-line text field with Herdr's editing keys.
use igris_core::secret::Secret;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    None,
    Changed,
    Commit,
    Cancel,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Input {
    text: String,
    /// In characters, 0..=len.
    cursor: usize,
    /// A key is being typed: shown as bullets, hidden from `Debug`, taken once with `take_secret`.
    masked: bool,
}

impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = if self.masked { "***" } else { &self.text };
        f.debug_struct("Input")
            .field("text", &text)
            .field("cursor", &self.cursor)
            .field("masked", &self.masked)
            .finish()
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        if self.masked {
            drop(self.take_secret());
        }
    }
}

// shortcut: char boundaries, not graphemes; upgrade if combining marks are reported.
impl Input {
    /// An empty field for a key, with enough room to avoid reallocating for most keys.
    pub fn masked() -> Input {
        Input {
            text: String::with_capacity(256),
            cursor: 0,
            masked: true,
        }
    }

    /// The text as it is shown: one `bullet` per character when masked, the text itself otherwise.
    pub fn shown(&self, bullet: char) -> String {
        if self.masked {
            bullet.to_string().repeat(self.len())
        } else {
            self.text.clone()
        }
    }

    /// Hand the typed text over as a `Secret` and leave the field empty. The text moves; it is not
    /// copied, and the `Secret` overwrites it when dropped.
    pub fn take_secret(&mut self) -> Secret {
        self.cursor = 0;
        Secret::new(std::mem::take(&mut self.text))
    }

    pub fn new(value: &str) -> Input {
        Input {
            text: value.to_string(),
            cursor: value.chars().count(),
            masked: false,
        }
    }

    pub fn value(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    fn byte(&self, char_index: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_index)
            .map_or(self.text.len(), |(b, _)| b)
    }

    fn remove(&mut self, from: usize, to: usize) {
        let (a, b) = (self.byte(from), self.byte(to));
        self.text.replace_range(a..b, "");
        if self.masked {
            // Moving bytes left can leave a copy of the old tail in spare capacity.
            // SAFETY: Only bytes beyond the current length are written. The UTF-8 text is intact.
            let bytes = unsafe { self.text.as_mut_vec() };
            for byte in &mut bytes.spare_capacity_mut()[..b - a] {
                // SAFETY: Each byte is a valid, exclusive place to write.
                unsafe { std::ptr::write_volatile(byte, std::mem::MaybeUninit::new(0)) };
            }
        }
        self.cursor = from;
    }

    fn word_back(&self) -> usize {
        let mut chars = self.text[..self.byte(self.cursor)].chars().rev().peekable();
        let mut i = self.cursor;
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
            i -= 1;
        }
        while chars.peek().is_some_and(|c| !c.is_whitespace()) {
            chars.next();
            i -= 1;
        }
        i
    }

    fn word_forward(&self) -> usize {
        let mut chars = self.text[self.byte(self.cursor)..].chars().peekable();
        let mut i = self.cursor;
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
            i += 1;
        }
        while chars.peek().is_some_and(|c| !c.is_whitespace()) {
            chars.next();
            i += 1;
        }
        i
    }

    pub fn insert(&mut self, c: char) {
        let b = self.byte(self.cursor);
        let needed = self.text.len() + c.len_utf8();
        if self.masked && needed > self.text.capacity() {
            let mut text =
                String::with_capacity(needed.max(self.text.capacity().saturating_mul(2)));
            text.push_str(&self.text);
            drop(Secret::new(std::mem::replace(&mut self.text, text)));
        }
        self.text.insert(b, c);
        self.cursor += 1;
    }

    /// A paste is one line: line breaks become spaces.
    pub fn paste(&mut self, s: &str) {
        for c in s.chars() {
            let c = if c == '\n' || c == '\r' { ' ' } else { c };
            self.paste_exact(c.encode_utf8(&mut [0; 4]));
        }
    }

    /// Preserve all pasted characters when the caller treats the text as data.
    pub fn paste_exact(&mut self, s: &str) {
        for c in s.chars() {
            self.insert(c);
        }
    }

    pub fn handle(&mut self, key: KeyEvent) -> InputEvent {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // Every edit inserts or removes text, so a changed length is a changed text (and no copy of
        // a typed key is left behind).
        let before = self.text.len();
        match key.code {
            KeyCode::Esc => return InputEvent::Cancel,
            KeyCode::Enter => return InputEvent::Commit,
            KeyCode::Left if alt => self.cursor = self.word_back(),
            KeyCode::Right if alt => self.cursor = self.word_forward(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.len(),
            KeyCode::Backspace if self.cursor > 0 => self.remove(self.cursor - 1, self.cursor),
            KeyCode::Delete if self.cursor < self.len() => {
                self.remove(self.cursor, self.cursor + 1)
            }
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.len(),
            KeyCode::Char('u') if ctrl => self.remove(0, self.cursor),
            KeyCode::Char('k') if ctrl => self.remove(self.cursor, self.len()),
            KeyCode::Char('w') if ctrl => self.remove(self.word_back(), self.cursor),
            KeyCode::Char('b') if alt => self.cursor = self.word_back(),
            KeyCode::Char('f') if alt => self.cursor = self.word_forward(),
            KeyCode::Char(c) if !ctrl && !alt => self.insert(c),
            _ => {}
        }
        if self.text.len() != before {
            InputEvent::Changed
        } else {
            InputEvent::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }
    fn ctrl(c: char) -> KeyEvent {
        key(KeyCode::Char(c), KeyModifiers::CONTROL)
    }
    fn alt(c: char) -> KeyEvent {
        key(KeyCode::Char(c), KeyModifiers::ALT)
    }
    fn plain(code: KeyCode) -> KeyEvent {
        key(code, KeyModifiers::NONE)
    }

    #[test]
    fn deleting_words_lines_and_characters() {
        let mut i = Input::new("hello world");
        i.handle(ctrl('w'));
        assert_eq!(i.value(), "hello ");
        i.handle(ctrl('u'));
        assert_eq!(i.value(), "");

        let mut i = Input::new("hello world");
        i.handle(ctrl('a'));
        i.handle(ctrl('k'));
        assert_eq!(i.value(), "");

        let mut i = Input::new("hello world");
        i.handle(plain(KeyCode::Left));
        i.handle(plain(KeyCode::Backspace));
        assert_eq!(
            i.value(),
            "hello word",
            "deletes the second-to-last character"
        );
        i.handle(plain(KeyCode::Delete));
        assert_eq!(
            i.value(),
            "hello wor",
            "Delete takes the character under the cursor"
        );
    }

    #[test]
    fn moving_by_words_and_to_the_ends() {
        let mut i = Input::new("hello world");
        i.handle(alt('b'));
        assert_eq!(i.cursor(), 6, "start of `world`");
        i.handle(alt('b'));
        assert_eq!(i.cursor(), 0);
        i.handle(alt('f'));
        assert_eq!(i.cursor(), 5, "end of `hello`");
        i.handle(plain(KeyCode::End));
        assert_eq!(i.cursor(), 11);
        i.handle(plain(KeyCode::Home));
        assert_eq!(i.cursor(), 0);
        i.handle(ctrl('e'));
        assert_eq!(i.cursor(), 11);
    }

    #[test]
    fn typing_inserts_at_the_cursor_and_reports_changes() {
        let mut i = Input::new("ac");
        i.handle(plain(KeyCode::Left));
        assert_eq!(i.handle(plain(KeyCode::Char('b'))), InputEvent::Changed);
        assert_eq!(i.value(), "abc");
        assert_eq!(
            i.handle(plain(KeyCode::Left)),
            InputEvent::None,
            "moving is not a change"
        );
    }

    #[test]
    fn enter_commits_and_esc_cancels() {
        let mut i = Input::new("x");
        assert_eq!(i.handle(plain(KeyCode::Enter)), InputEvent::Commit);
        assert_eq!(i.handle(plain(KeyCode::Esc)), InputEvent::Cancel);
        assert_eq!(i.value(), "x");
    }

    #[test]
    fn a_paste_is_one_line() {
        let mut i = Input::new("");
        i.paste("a\nb");
        assert_eq!(i.value(), "a b");
        assert_eq!(i.cursor(), 3);
    }

    #[test]
    fn task_paste_preserves_newlines_and_escape_sequences() {
        let mut i = Input::new("");
        i.paste_exact("first\n\u{1b}[31msecond");
        assert_eq!(i.value(), "first\n\u{1b}[31msecond");
    }

    #[test]
    fn multibyte_text_never_splits_a_character() {
        let mut i = Input::new("héllo ünï");
        i.handle(ctrl('w'));
        assert_eq!(i.value(), "héllo ");
        i.handle(plain(KeyCode::Backspace));
        i.handle(plain(KeyCode::Backspace));
        assert_eq!(i.value(), "héll");
    }

    fn typed(i: &mut Input, s: &str) {
        for c in s.chars() {
            i.handle(plain(KeyCode::Char(c)));
        }
    }

    #[test]
    fn take_secret_empties_the_input() {
        let mut i = Input::masked();
        typed(&mut i, "sk-test-123");
        let s = i.take_secret();
        assert!(!s.is_empty());
        assert_eq!((i.value(), i.cursor()), ("", 0));
    }

    #[test]
    fn debug_of_an_input_holding_a_secret_hides_the_text() {
        let mut i = Input::masked();
        typed(&mut i, "sk-test-123");
        let d = format!("{i:?}");
        assert!(
            !d.contains("sk-test-123") && d.contains("masked: true"),
            "{d}"
        );
    }

    #[test]
    fn an_unmasked_input_still_shows_its_text_in_debug() {
        assert!(format!("{:?}", Input::new("hello")).contains("hello"));
    }

    #[test]
    fn editing_a_masked_input_wipes_bytes_left_past_the_new_length() {
        let mut input = Input::masked();
        input.paste("aébc");
        let old_len = input.text.len();
        input.remove(1, 2);
        assert_eq!(input.value(), "abc");
        // SAFETY: The allocation has not moved and the old length was initialized by paste.
        let bytes = unsafe { std::slice::from_raw_parts(input.text.as_ptr(), old_len) };
        assert!(bytes[input.text.len()..].iter().all(|b| *b == 0));
    }

    #[test]
    fn editing_a_masked_input_works_like_any_input() {
        let mut i = Input::masked();
        typed(&mut i, "ab");
        i.handle(plain(KeyCode::Left));
        assert_eq!(i.handle(plain(KeyCode::Char('c'))), InputEvent::Changed);
        assert_eq!(i.value(), "acb");
        assert_eq!(i.handle(plain(KeyCode::Left)), InputEvent::None);
    }

    #[test]
    fn shown_is_one_bullet_per_character_only_when_masked() {
        let mut m = Input::masked();
        typed(&mut m, "héllo");
        assert_eq!(m.shown('▪'), "▪▪▪▪▪");
        assert_eq!(Input::new("héllo").shown('▪'), "héllo");
    }

    #[test]
    fn keys_at_the_edges_do_nothing_and_do_not_panic() {
        let mut i = Input::new("");
        for code in [
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Home,
        ] {
            assert_eq!(i.handle(plain(code)), InputEvent::None);
        }
        i.handle(ctrl('w'));
        i.handle(alt('b'));
        assert_eq!((i.value(), i.cursor()), ("", 0));
    }
}
