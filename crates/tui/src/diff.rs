//! The diff view's text: `git diff`'s output read once into lines and files, then laid out in
//! rows for the width of the window, or of the selected task's pane.

use igris_core::text::clean;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthChar;

use crate::view::{MIN, WIDE, wrap};

/// The file list's width beside the diff, its border included.
pub const SIDE: u16 = 36;
/// Marks the file being read, in the list.
const HERE: &str = "▸";
/// How the core starts the line it ends a cut diff with. Git never starts a line so.
const CUT: &str = "… cut at ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// What comes before the diff, and lines git's format doesn't explain.
    Text,
    /// A file's first line, `diff --git …`.
    File,
    /// The rest of a file's header, and notes such as "\ No newline at end of file".
    Meta,
    Hunk,
    Added,
    Removed,
    Context,
    /// A file in the list above the diff, by its place in `Diff::files`.
    Listed(usize),
}

impl Kind {
    /// A tint sets both colours, from the part of the palette terminal themes leave alone, so
    /// it reads the same on a light and a dark terminal.
    pub fn style(self) -> Style {
        let tint = |bg| Style::new().fg(Color::Indexed(231)).bg(Color::Indexed(bg));
        match self {
            Kind::Added => tint(22),
            Kind::Removed => tint(52),
            Kind::Hunk => tint(24),
            Kind::File => Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED),
            Kind::Meta => Style::new().add_modifier(Modifier::BOLD),
            Kind::Text | Kind::Context | Kind::Listed(_) => Style::new(),
        }
    }

    fn numbered(self) -> bool {
        matches!(self, Kind::Added | Kind::Removed | Kind::Context)
    }
}

struct Line {
    kind: Kind,
    /// Cleaned.
    text: String,
    old: Option<usize>,
    new: Option<usize>,
    file: Option<usize>,
}

/// One changed file; its names are cleaned.
struct File {
    /// Git's letter: Added, Modified, Deleted, Renamed or Copied.
    status: char,
    path: String,
    /// The name before a rename or copy.
    from: Option<String>,
    added: usize,
    removed: usize,
    binary: bool,
    /// The diff ends inside this file, so the counts are too low.
    cut: bool,
}

/// A row as laid out; its text is the overlay's line at the same place.
pub struct Row {
    pub kind: Kind,
    /// The line it shows, to find the place again at another width.
    line: usize,
    /// The old and new line numbers; blank where a long line goes on.
    pub gutter: String,
    file: Option<usize>,
}

#[cfg(test)]
thread_local! {
    /// How many diffs this test has parsed.
    pub static PARSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The diff behind an overlay.
pub struct Diff {
    lines: Vec<Line>,
    files: Vec<File>,
    /// The line the list goes above in a narrow window.
    list_at: usize,
    cut: bool,
    /// A line number's width in the gutter.
    digits: usize,
    pub rows: Vec<Row>,
    /// Whether the list is beside the diff, not in the rows.
    pub beside: bool,
    /// The file being read.
    pub at: Option<usize>,
}

impl Diff {
    /// Reads `git diff`'s output; `intro`, already cleaned, comes before it.
    pub fn new(intro: Vec<String>, diff: &str) -> Diff {
        #[cfg(test)]
        PARSED.with(|n| n.set(n.get() + 1));
        let mut d = Diff {
            list_at: intro.len(),
            lines: vec![],
            files: vec![],
            cut: false,
            digits: 1,
            rows: vec![],
            beside: false,
            at: None,
        };
        for l in intro {
            d.push(Kind::Text, l);
        }
        let (body, notice) = match diff.rsplit_once('\n') {
            Some((body, last)) if last.starts_with(CUT) => (body, Some(last)),
            _ => (diff, None),
        };
        // The next line's numbers, and how many lines the hunk still has, old and new. Only
        // these tell a removed line "-- x" from a header.
        let (mut old, mut new) = (0, 0);
        let (mut olds, mut news) = (0, 0);
        for l in body.lines() {
            let first = l.bytes().next();
            let kind = match first {
                Some(b'+') if news > 0 => Kind::Added,
                Some(b'-') if olds > 0 => Kind::Removed,
                // Git can be set to print an empty context line without its space.
                Some(b' ') | None if olds > 0 && news > 0 => Kind::Context,
                Some(b'\\') => Kind::Meta,
                _ => {
                    (olds, news) = (0, 0);
                    if let Some(h) = hunk(l) {
                        (old, olds, new, news) = h;
                        Kind::Hunk
                    } else {
                        d.header(l)
                    }
                }
            };
            d.push(kind, code(l));
            let Some(line) = d.lines.last_mut().filter(|_| kind.numbered()) else {
                continue;
            };
            if kind != Kind::Added {
                line.old = Some(old);
                (old, olds) = (old.saturating_add(1), olds - 1);
            }
            if kind != Kind::Removed {
                line.new = Some(new);
                (new, news) = (new.saturating_add(1), news - 1);
            }
            d.digits = d.digits.max(old.max(new).to_string().len());
            if let Some(f) = d.files.last_mut() {
                f.added += usize::from(kind == Kind::Added);
                f.removed += usize::from(kind == Kind::Removed);
            }
        }
        if let Some(n) = notice {
            d.cut = true;
            if let Some(f) = d.files.last_mut() {
                f.cut = true;
            }
            d.push(Kind::Meta, clean(n));
        }
        d
    }

    fn push(&mut self, kind: Kind, text: String) {
        self.lines.push(Line {
            kind,
            text,
            old: None,
            new: None,
            file: self.files.len().checked_sub(1),
        });
    }

    /// Takes in a line outside the hunks.
    fn header(&mut self, l: &str) -> Kind {
        if let Some(names) = l.strip_prefix("diff --git ") {
            self.files.push(File {
                status: 'M',
                path: clean(&same_name(names).unwrap_or_else(|| names.to_owned())),
                from: None,
                added: 0,
                removed: 0,
                binary: false,
                cut: false,
            });
            return Kind::File;
        }
        let Some(f) = self.files.last_mut() else {
            return Kind::Text;
        };
        let renamed = [("rename ", 'R'), ("copy ", 'C')]
            .into_iter()
            .find_map(|(p, status)| Some((status, l.strip_prefix(p)?)));
        if l.starts_with("new file mode ") {
            f.status = 'A';
        } else if l.starts_with("deleted file mode ") {
            f.status = 'D';
        } else if l.starts_with("Binary files ") {
            f.binary = true;
        } else if let Some((status, l)) = renamed {
            f.status = status;
            if let Some(from) = l.strip_prefix("from ") {
                f.from = Some(clean(&unquote(from)));
            } else if let Some(to) = l.strip_prefix("to ") {
                f.path = clean(&unquote(to));
            }
        }
        Kind::Meta
    }

    pub fn has_files(&self) -> bool {
        !self.files.is_empty()
    }

    /// Cuts the lines into rows for a window this wide, and gives the rows' text.
    pub fn lay(&mut self, width: u16) -> Vec<String> {
        // Below the smallest window nothing is drawn.
        let width = width.max(MIN.0);
        self.beside = width >= WIDE && self.has_files();
        let side = if self.beside { SIDE } else { 0 };
        self.cut_rows(usize::from(width - 2 - side))
    }

    /// The same for a box this wide inside, with the files always above the diff.
    pub fn lay_in(&mut self, width: u16) -> Vec<String> {
        self.beside = false;
        self.cut_rows(usize::from(width).max(1))
    }

    fn cut_rows(&mut self, w: usize) -> Vec<String> {
        let (mut rows, mut texts) = (vec![], vec![]);
        let mut add = |kind, line, gutter, file, text| {
            rows.push(Row {
                kind,
                line,
                gutter,
                file,
            });
            texts.push(text);
        };
        for (i, l) in self.lines.iter().enumerate() {
            if i == self.list_at && self.has_files() && !self.beside {
                add(Kind::Text, i, String::new(), None, self.list_title());
                for n in 0..self.files.len() {
                    add(
                        Kind::Listed(n),
                        i,
                        String::new(),
                        None,
                        self.listed(n, w, false),
                    );
                }
                add(Kind::Text, i, String::new(), None, String::new());
            }
            let mut gutter = String::new();
            let mut indent = String::new();
            if l.kind.numbered() {
                let n = |n: Option<usize>| n.map_or(String::new(), |n| n.to_string());
                let d = self.digits;
                gutter = format!("{:>d$} {:>d$} ", n(l.old), n(l.new));
            } else if l.kind == Kind::Text {
                // What goes on of a commit's message can't pass for the next detail.
                let spaces = l.text.chars().take_while(|c| *c == ' ').count();
                indent = " ".repeat(spaces.min(4));
            }
            let room = w.saturating_sub(gutter.len() + indent.len()).max(1);
            let text = l.text.strip_prefix(indent.as_str()).unwrap_or(&l.text);
            for part in wrap(text, room) {
                let blank = " ".repeat(gutter.len());
                let gutter = std::mem::replace(&mut gutter, blank);
                add(l.kind, i, gutter, l.file, format!("{indent}{part}"));
            }
        }
        self.rows = rows;
        texts
    }

    /// The first row of a line (`line_at`, before the rows were laid out again).
    pub fn row_of(&self, line: usize) -> usize {
        self.rows.iter().position(|r| r.line >= line).unwrap_or(0)
    }

    pub fn line_at(&self, row: usize) -> usize {
        self.rows.get(row).map_or(0, |r| r.line)
    }

    /// Marks the file at this row as the one being read.
    pub fn read(&mut self, row: usize) {
        self.at = self.rows.get(row).and_then(|r| r.file);
    }

    /// Marks file `i` as the one being read, and gives its first row.
    pub fn jump(&mut self, i: usize) -> Option<usize> {
        let row = self.rows.iter().position(|r| r.file == Some(i))?;
        self.at = Some(i);
        Some(row)
    }

    /// The file after the one being read, or before it; the same one at either end.
    pub fn step(&self, next: bool) -> Option<usize> {
        match self.at {
            None => (next && self.has_files()).then_some(0),
            Some(i) if next => Some((i + 1).min(self.files.len() - 1)),
            Some(i) => Some(i.saturating_sub(1)),
        }
    }

    pub fn list_title(&self) -> String {
        let cut = if self.cut { ", cut short" } else { "" };
        format!("Changed files: {}{cut}", self.files.len())
    }

    /// The files in a list this high, those around the one being read.
    pub fn list_rows(&self, height: usize) -> std::ops::Range<usize> {
        let height = height.max(1);
        let page = self.at.unwrap_or(0) / height * height;
        let from = page.min(self.files.len().saturating_sub(height));
        from..(from + height).min(self.files.len())
    }

    /// A file's row in the list, `w` columns wide: its mark, letter, path and counts.
    pub fn listed(&self, i: usize, w: usize, here: bool) -> String {
        let f = &self.files[i];
        let mark = if here { HERE } else { " " };
        let mut counts = if f.binary {
            "binary".to_owned()
        } else {
            format!("+{} -{}", f.added, f.removed)
        };
        if f.cut {
            counts.push_str(" (cut)");
        }
        let path = match &f.from {
            Some(from) => format!("{from} → {}", f.path),
            None => f.path.clone(),
        };
        // The mark, the letter and two spaces before the counts.
        let room = w.saturating_sub(counts.len() + 6);
        let path = tail(&path, room);
        let pad = " ".repeat(room.saturating_sub(columns(&path)));
        format!("{mark} {} {path}{pad}  {counts}", f.status)
    }

    /// Which file is being read, for the view's border.
    pub fn place(&self, w: usize) -> Option<String> {
        let i = self.at?;
        let s = format!("file {} of {}: ", i + 1, self.files.len());
        let path = tail(&self.files[i].path, w.saturating_sub(s.len()));
        Some(s + &path)
    }
}

/// A line of the diff, cleaned; its tabs are spaces, as in a notice.
fn code(l: &str) -> String {
    clean(&l.trim_end_matches('\t').replace('\t', "    "))
}

/// The old start and count, then the new ones, of `@@ -a,b +c,d @@`; a count left out is 1.
fn hunk(l: &str) -> Option<(usize, usize, usize, usize)> {
    let (old, rest) = l.strip_prefix("@@ -")?.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |s: &str| {
        let (start, count) = s.split_once(',').unwrap_or((s, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    let ((a, b), (c, d)) = (range(old)?, range(new)?);
    Some((a, b, c, d))
}

/// The one path in `a/<path> b/<path>`. Spaces in it make the line ambiguous, but without a
/// rename (which has lines of its own) both halves are the same.
fn same_name(names: &str) -> Option<String> {
    let mid = names.len() / 2;
    if names.as_bytes().get(mid) != Some(&b' ') {
        return None;
    }
    let (a, b) = (unquote(&names[..mid]), unquote(&names[mid + 1..]));
    match (a.strip_prefix("a/"), b.strip_prefix("b/")) {
        (Some(x), Some(y)) if x == y => Some(x.to_owned()),
        // The user's git can be set to leave the prefixes out.
        _ => (a == b).then_some(a),
    }
}

/// A path as git prints it: one with special characters is in quotes, with C's escapes.
fn unquote(s: &str) -> String {
    let Some(q) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return s.to_owned();
    };
    let mut out = vec![];
    let mut b = q.bytes().peekable();
    while let Some(c) = b.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        out.push(match b.next() {
            Some(d @ b'0'..=b'3') => {
                // Always three digits, so the first is at most 3.
                let mut n = d - b'0';
                for _ in 0..2 {
                    if let Some(d) = b.next_if(|d| (b'0'..=b'7').contains(d)) {
                        n = n * 8 + (d - b'0');
                    }
                }
                n
            }
            Some(b'a') => 7,
            Some(b'b') => 8,
            Some(b't') => b'\t',
            Some(b'n') => b'\n',
            Some(b'v') => 11,
            Some(b'f') => 12,
            Some(b'r') => b'\r',
            Some(c) => c,
            None => b'\\',
        });
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn columns(s: &str) -> usize {
    s.chars().filter_map(UnicodeWidthChar::width).sum()
}

/// The end of a path, where its file's name is, in at most `w` columns.
fn tail(s: &str, w: usize) -> String {
    if columns(s) <= w {
        return s.to_owned();
    }
    let (mut at, mut used) = (s.len(), 1);
    for (i, c) in s.char_indices().rev() {
        used += c.width().unwrap_or(0);
        if used > w {
            break;
        }
        at = i;
    }
    format!("…{}", &s[at..])
}

#[cfg(test)]
mod tests {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
    use igris_contracts::CardKind;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::{Buffer, Cell};
    use ratatui::style::{Color, Modifier};

    use crate::app::tests::{auto_card, land_card, with_cards};
    use crate::app::{Model, Msg, update};

    /// What git 2 printed for `git diff --no-color -M`, with every kind of file.
    const DIFF: &str = r#"diff --git a/an empty file b/an empty file
new file mode 100644
index 0000000..e69de29
diff --git "a/caf\303\251.txt" "b/caf\303\251.txt"
index d905d9d..4d1ae35 100644
--- "a/caf\303\251.txt"
+++ "b/caf\303\251.txt"
@@ -1 +1 @@
-e
+f
\ No newline at end of file
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index b023018..0000000
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git a/logo.png b/logo.png
index d5d0b8b..4a27031 100644
Binary files a/logo.png and b/logo.png differ
diff --git a/old.txt b/new name.txt
similarity index 71%
rename from old.txt
rename to new name.txt
index b414108..d0549c3 100644
--- a/old.txt
+++ b/new name.txt	
@@ -3,4 +3,4 @@
 3
 4
 5
-6
+six
diff --git a/run.sh b/run.sh
old mode 100644
new mode 100755
diff --git a/src/a file.sql b/src/a file.sql
index 9267e62..f9572b1 100644
--- a/src/a file.sql	
+++ b/src/a file.sql	
@@ -1,3 +1,3 @@
 one
--- old
+++ new
 two
diff --git a/src/main.rs b/src/main.rs
new file mode 100644
index 0000000..7882736
--- /dev/null
+++ b/src/main.rs
@@ -0,0 +1,3 @@
+fn main() {
+	go();
+}"#;

    fn press(m: &mut Model, keys: &[KeyCode]) {
        for k in keys {
            let k = KeyEvent::new(*k, KeyModifiers::NONE);
            assert_eq!(update(m, Msg::Term(Event::Key(k))), None);
        }
    }

    fn mouse(m: &mut Model, kind: MouseEventKind, column: u16, row: u16) {
        let e = crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(update(m, Msg::Term(Event::Mouse(e))), None);
    }

    fn click(m: &mut Model, column: u16, row: usize) {
        mouse(
            m,
            MouseEventKind::Down(MouseButton::Left),
            column,
            row as u16,
        );
    }

    fn open(mut card: igris_contracts::Card, text: &str, size: (u16, u16)) -> Model {
        match &mut card.kind {
            CardKind::Automation { diff, .. } => *diff = text.into(),
            CardKind::Land { view, .. } => view.diff = text.into(),
            _ => panic!("no diff on this card"),
        }
        let mut m = with_cards(vec![card]);
        m.size = size;
        let k = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
        update(&mut m, Msg::Term(Event::Key(k)));
        press(&mut m, &[KeyCode::Char('v'), KeyCode::Enter]);
        assert!(m.overlay.is_some());
        m
    }

    /// The automation card's view: the diff alone.
    fn auto(text: &str, size: (u16, u16)) -> Model {
        open(auto_card("t-1"), text, size)
    }

    fn draw(m: &Model) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(m.size.0, m.size.1)).unwrap();
        t.draw(|f| crate::view::view(m, f)).unwrap();
        t.backend().buffer().clone()
    }

    fn screen(m: &Model) -> Vec<String> {
        let b = draw(m);
        let row = |y| (0..b.area.width).map(|x| b[(x, y)].symbol()).collect();
        (0..b.area.height).map(row).collect()
    }

    /// The screen row that holds `needle`.
    fn row(m: &Model, needle: &str) -> usize {
        let s = screen(m);
        s.iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no {needle:?}:\n{}", s.join("\n")))
    }

    /// The first cell of `needle`, and the last one inside the border of its row.
    fn cells(m: &Model, needle: &str) -> (Cell, Cell) {
        let y = row(m, needle);
        let line = &screen(m)[y];
        let x = line[..line.find(needle).unwrap()].chars().count() as u16;
        let b = draw(m);
        (
            b[(x, y as u16)].clone(),
            b[(m.size.0 - 2, y as u16)].clone(),
        )
    }

    /// The paths of the rows marked as the file being read.
    fn marked(m: &Model) -> Vec<String> {
        let rows = screen(m).into_iter().filter(|l| l.contains('▸'));
        rows.map(|l| {
            let l = l.split('▸').nth(1).unwrap().trim_start()[2..].to_owned();
            l.split("  ").next().unwrap().to_owned()
        })
        .collect()
    }

    fn footer(m: &Model) -> String {
        screen(m).pop().unwrap()
    }

    /// WCAG contrast of two colours of the 256-colour cube.
    fn contrast(a: Color, b: Color) -> f64 {
        let light = |c: Color| {
            let Color::Indexed(i @ 16..=231) = c else {
                panic!("{c:?} follows the terminal's theme")
            };
            let part = |n: u8| {
                let v = [0., 95., 135., 175., 215., 255.][usize::from(n % 6)] / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    f64::powf((v + 0.055) / 1.055, 2.4)
                }
            };
            let i = i - 16;
            0.2126 * part(i / 36) + 0.7152 * part(i / 6) + 0.0722 * part(i) + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn added_removed_hunks_and_files_each_look_different_and_keep_their_signs() {
        let m = auto(DIFF, (80, 80));
        let (add, add_end) = cells(&m, "+six");
        let (del, del_end) = cells(&m, "-6");
        let (hunk, _) = cells(&m, "@@ -3,4 +3,4 @@");
        let (file, _) = cells(&m, "diff --git a/old.txt b/new name.txt");
        // Each tint sets both colours, so it reads the same on a light and a dark terminal.
        for c in [&add, &del, &hunk] {
            assert!(contrast(c.fg, c.bg) >= 7., "{c:?}");
        }
        assert!(add.bg != del.bg && add.bg != hunk.bg && del.bg != hunk.bg);
        assert_eq!((add.bg, del.bg), (add_end.bg, del_end.bg), "the whole row");
        assert!(file.modifier.contains(Modifier::REVERSED | Modifier::BOLD));
        let y = row(&m, "│5 5  5 ");
        let code = &draw(&m)[(6, y as u16)];
        assert_eq!(code.symbol(), "5");
        assert_eq!((code.fg, code.bg), (Color::Reset, Color::Reset));
    }

    #[test]
    fn old_and_new_line_numbers_stand_in_a_dim_gutter() {
        let m = auto(DIFF, (80, 80));
        for l in [
            "│5 5  5 ",
            "│6   -6 ",
            "│  6 +six ",
            "│2   --- old ",
            "│  2 +++ new ",
        ] {
            let y = row(&m, l);
            let c = &draw(&m)[(1, y as u16)];
            assert!(c.modifier.contains(Modifier::DIM), "{l}");
            assert_eq!(c.bg, Color::Reset, "{l}");
        }
        // Numbers of different lengths keep the code in one column.
        let m = auto(
            "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -9,2 +99,2 @@ fn\n a\n-b\n+c",
            (80, 24),
        );
        row(&m, "│  9  99  a");
        row(&m, "│ 10     -b");
        row(&m, "│    100 +c");
    }

    #[test]
    fn a_narrow_window_lists_the_files_above_the_diff() {
        let m = auto(DIFF, (80, 80));
        let s = screen(&m);
        assert!(s[1].contains("Changed files: 8"), "{}", s.join("\n"));
        for (i, (file, count)) in [
            ("A an empty file", "+0 -0"),
            ("M café.txt", "+1 -1"),
            ("D gone.txt", "+0 -1"),
            ("M logo.png", "binary"),
            ("R old.txt → new name.txt", "+1 -1"),
            ("M run.sh", "+0 -0"),
            ("M src/a file.sql", "+1 -1"),
            ("A src/main.rs", "+3 -0"),
        ]
        .into_iter()
        .enumerate()
        {
            let l = &s[i + 2];
            assert!(l.contains(file) && l.contains(count), "{file}: {l}");
        }
        assert!(row(&m, "diff --git a/an empty file") > 9);
        // Everything git printed is still there.
        let all = s.join("\n");
        for l in DIFF.lines().filter(|l| !l.contains('\t')) {
            assert!(all.contains(l), "{l}");
        }
        assert!(all.contains("+    go();"), "a tab is shown as spaces");
    }

    #[test]
    fn a_window_of_110_columns_shows_the_files_beside_the_diff() {
        let m = auto(DIFF, (110, 40));
        let s = screen(&m);
        assert!(s[1].contains("Changed files: 8"), "{}", s.join("\n"));
        assert!(s[1].contains("diff --git a/an empty file"), "{}", s[1]);
        assert!(s[9].contains("A src/main.rs") && s[9].contains("+3 -0"));
        // It stays while the diff scrolls.
        let mut m = m;
        press(&mut m, &[KeyCode::End]);
        assert!(screen(&m)[9].contains("A src/main.rs"));
        let s = screen(&auto(DIFF, (109, 40)));
        assert!(!s[1].contains("diff --git"), "{}", s[1]);
    }

    #[test]
    fn the_commit_details_come_before_the_list_and_the_diff() {
        for w in [80, 120] {
            let m = open(land_card("t-1", &[], 0), DIFF, (w, 90));
            let first = row(&m, "Author and committer are what git recorded");
            assert_eq!(first, 1);
            let title = row(&m, "│git diff ta49000 m3rge00");
            let diff = row(&m, "diff --git a/an empty file");
            assert!(first < title && title < diff);
            if w == 80 {
                let list = row(&m, "Changed files: 8");
                assert!(title < list && list < diff);
            }
        }
    }

    #[test]
    fn n_and_p_jump_between_files_and_the_file_being_read_is_marked() {
        for w in [80, 120] {
            let mut m = open(land_card("t-1", &[], 0), DIFF, (w, 24));
            assert!(footer(&m).contains("n/p next/previous file"), "{w}");
            assert!(footer(&m).contains("esc close"), "{w}");
            press(&mut m, &[KeyCode::Char('p')]);
            assert_eq!(m.overlay.as_ref().unwrap().top, 0, "no file before");
            press(&mut m, &[KeyCode::Char('n')]);
            assert!(screen(&m)[1].contains("diff --git a/an empty file"));
            press(&mut m, &[KeyCode::Char('n')]);
            assert!(screen(&m)[1].contains(r#"diff --git "a/caf\303\251.txt""#));
            assert!(screen(&m)[22].contains("file 2 of 8: café.txt"), "{w}");
            if w == 120 {
                assert_eq!(marked(&m), ["café.txt"]);
            }
            press(&mut m, &[KeyCode::Char('n'), KeyCode::Char('p')]);
            assert!(screen(&m)[22].contains("file 2 of 8: café.txt"), "{w}");
            // The last files are too short to reach the top, and each is still reached.
            for i in 3..=8 {
                press(&mut m, &[KeyCode::Char('n')]);
                assert!(screen(&m)[22].contains(&format!("file {i} of 8")), "{w}");
            }
            press(&mut m, &[KeyCode::Char('n')]);
            assert!(screen(&m)[22].contains("file 8 of 8: src/main.rs"));
            press(&mut m, &[KeyCode::Char('p')]);
            assert!(screen(&m)[22].contains("file 7 of 8"));
            // Scrolling marks the file at the top.
            press(&mut m, &[KeyCode::Home]);
            assert!(!screen(&m)[22].contains("file "));
            let y = row_in(&m, "diff --git a/gone.txt");
            press(&mut m, &vec![KeyCode::Down; y + 3]);
            assert!(screen(&m)[22].contains("file 3 of 8: gone.txt"));
            press(&mut m, &[KeyCode::End]);
            assert!(screen(&m)[22].contains("file 8 of 8"));
        }
    }

    /// The view's row that starts with `text`.
    fn row_in(m: &Model, text: &str) -> usize {
        let o = m.overlay.as_ref().unwrap();
        o.lines.iter().position(|l| l.starts_with(text)).unwrap()
    }

    #[test]
    fn a_click_on_a_file_jumps_to_it() {
        for w in [80, 120] {
            let mut m = auto(DIFF, (w, 24));
            let y = row(&m, "D gone.txt");
            click(&mut m, 6, y);
            assert!(screen(&m)[1].contains("diff --git a/gone.txt"), "{w}");
            assert!(screen(&m)[22].contains("file 3 of 8"), "{w}");
            // Elsewhere a click does nothing, and never reaches the card below.
            let top = m.overlay.as_ref().unwrap().top;
            for (x, y) in [(0, 3), (w - 5, 3), (5, 0), (5, 22), (5, 23)] {
                click(&mut m, x, y);
                assert_eq!(m.overlay.as_ref().unwrap().top, top, "{x},{y}");
            }
            assert_eq!(m.pick, None);
        }
    }

    #[test]
    fn a_long_list_follows_the_file_being_read_and_takes_clicks() {
        let diff: Vec<String> = (1..=60)
            .map(|i| {
                format!(
                    "diff --git a/f{i} b/f{i}\n@@ -1,20 +0,0 @@{}",
                    "\n-x".repeat(20)
                )
            })
            .collect();
        let mut m = auto(&diff.join("\n"), (120, 24));
        press(&mut m, &[KeyCode::Char('n'); 40]);
        assert_eq!(marked(&m), ["f41"]);
        let y = row(&m, "M f43 ");
        click(&mut m, 6, y);
        assert_eq!(marked(&m), ["f43"]);
        press(&mut m, &[KeyCode::End]);
        assert_eq!(marked(&m), ["f60"]);
    }

    #[test]
    fn a_diff_that_was_cut_short_says_so() {
        // As the core cuts it: anywhere, then a line saying where to see it whole.
        let notice = "… cut at 512 KiB; see all of it: git diff a b";
        for w in [80, 120] {
            let at = DIFF.find("+six").unwrap() + 2;
            let m = auto(&format!("{}\n{notice}", &DIFF[..at]), (w, 60));
            let s = screen(&m).join("\n");
            assert!(s.contains("Changed files: 5, cut short"), "{s}");
            assert!(s.contains("+1 -1 (cut)"), "{s}");
            assert_eq!(s.matches("(cut)").count(), 1, "{s}");
            assert!(s.contains(notice), "{s}");
        }
        // No cut leaves a half line that breaks it, in a header or inside a letter.
        for at in (0..DIFF.len()).filter(|i| DIFF.is_char_boundary(*i)) {
            let m = auto(&format!("{}\n{notice}", &DIFF[..at]), (80, 24));
            assert_eq!(m.overlay.unwrap().lines.last().unwrap(), notice);
        }
        // The same words in a file are code.
        let m = auto(
            &format!("diff --git a/x b/x\n@@ -0,0 +1 @@\n+{notice}"),
            (80, 24),
        );
        assert!(!screen(&m).join("\n").contains("cut short"));
    }

    #[test]
    fn paths_and_code_from_the_repo_are_cleaned() {
        let diff = "diff --git \"a/x\\033[2J\\ny\" \"b/x\\033[2J\\ny\"\n--- a\n+++ b\n\
                    @@ -1 +1 @@ \x1b[31m\n-\u{202e}evil\n+\x1b[2Jcode\r.\n\
                    diff --git a/\u{202e}z b/\u{202e}z\nold mode 1\nnew mode 2";
        for w in [80, 120] {
            let m = auto(diff, (w, 40));
            let s = screen(&m).join("\n");
            assert!(s.contains("M x\\u{1b}[2J\\u{a}y"), "{s}");
            assert!(s.contains("M \\u{202e}z"), "{s}");
            assert!(s.contains("-\\u{202e}evil"), "{s}");
            assert!(s.contains("+\\u{1b}[2Jcode\\u{d}."), "{s}");
            let bad = |c: char| c != '\n' && (c.is_control() || c == '\u{202e}');
            assert!(!s.contains(bad), "{s:?}");
            let lines = &m.overlay.as_ref().unwrap().lines;
            assert!(!lines.iter().any(|l| l.contains(|c| c == '\n' || bad(c))));
        }
    }

    #[test]
    fn a_long_line_wraps_so_none_of_it_is_hidden() {
        let long = format!("{}END", "x".repeat(150));
        let diff = format!("diff --git a/x b/x\n@@ -0,0 +1,2 @@\n+{long}\n+next");
        for w in [80, 120] {
            let m = auto(&diff, (w, 24));
            let (end, _) = cells(&m, "END");
            let (add, _) = cells(&m, "+next");
            assert_eq!(end.bg, add.bg, "{w}");
            row(&m, "2 +next");
        }
    }

    #[test]
    fn resizing_keeps_the_place_and_moves_the_list() {
        let mut m = auto(DIFF, (80, 24));
        press(&mut m, &[KeyCode::Char('n'); 3]);
        for w in [120, 80] {
            update(&mut m, Msg::Term(Event::Resize(w, 24)));
            let s = screen(&m);
            assert!(s[1].contains("diff --git a/gone.txt"), "{}", s.join("\n"));
            assert_eq!(s[1].contains("Changed files"), w == 120);
        }
        // Too small to draw: nothing breaks, and it comes back.
        update(&mut m, Msg::Term(Event::Resize(1, 1)));
        click(&mut m, 0, 0);
        draw(&m);
        update(&mut m, Msg::Term(Event::Resize(80, 24)));
        assert!(screen(&m)[1].contains("diff --git a/gone.txt"));
    }

    #[test]
    fn the_wheel_scrolls_the_diff_and_not_what_is_under_it() {
        let mut m = auto(DIFF, (80, 24));
        mouse(&mut m, MouseEventKind::ScrollDown, 20, 10);
        assert_eq!(m.overlay.as_ref().unwrap().top, 3);
        mouse(&mut m, MouseEventKind::ScrollUp, 20, 10);
        mouse(&mut m, MouseEventKind::ScrollUp, 20, 10);
        assert_eq!(m.overlay.as_ref().unwrap().top, 0);
    }

    #[test]
    fn the_diff_view_80x24_and_120x40() {
        for (name, size) in [
            ("diff_files_80x24", (80, 24)),
            ("diff_files_120x40", (120, 40)),
        ] {
            let mut m = open(land_card("t-1", &[], 0), DIFF, size);
            press(&mut m, &[KeyCode::Char('n'); 5]);
            insta::assert_snapshot!(name, screen(&m).join("\n"));
        }
    }

    #[test]
    fn a_diff_without_files_offers_no_file_keys() {
        for w in [80, 120] {
            let mut m = auto("", (w, 24));
            press(&mut m, &[KeyCode::Char('n'), KeyCode::Char('p')]);
            assert!(!footer(&m).contains("n/p"));
            assert!(!screen(&m).join("\n").contains("Changed files"));
        }
    }
}
