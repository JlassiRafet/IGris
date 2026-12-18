//! The IGRIS wordmark of `preview/wordmark.png`: block-pixel letters with a violet gradient and a
//! slim red plume over the G. The two half-block rows are the source; the large version and the
//! PNG come from the same pixels, so they can't drift apart.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

pub const ROWS: [&str; 2] = ["▀█▀ █▀▀ █▀█ ▀█▀ █▀▀", "▄█▄ █▄█ █▀▄ ▄█▄ ▄▄█"];
pub const WIDTH: u16 = 19;
/// One slim glyph that sweeps back like a plume, over the middle of the G.
pub const PLUME: char = 'ʅ';
const PLUME_COL: usize = 5;
/// The PNG's colours: light violet at the top left to deep violet at the bottom right.
const GLOW: (u8, u8, u8) = (0xb9, 0xa4, 0xff);
const DEEP: (u8, u8, u8) = (0x6a, 0x3d, 0xf0);
const RED: Color = Color::Rgb(0xff, 0x30, 0x38);

/// The letters as pixels, 4 rows by 19 columns, decoded from `ROWS`.
fn pixels() -> [[bool; WIDTH as usize]; 4] {
    let mut px = [[false; WIDTH as usize]; 4];
    for (r, text) in ROWS.iter().enumerate() {
        for (c, ch) in text.chars().enumerate() {
            px[2 * r][c] = matches!(ch, '▀' | '█');
            px[2 * r + 1][c] = matches!(ch, '▄' | '█');
        }
    }
    px
}

/// `t` runs 0.0 (top left) to 1.0 (bottom right).
fn shade(t: f32) -> Style {
    let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    Style::new().fg(Color::Rgb(
        mix(GLOW.0, DEEP.0),
        mix(GLOW.1, DEEP.1),
        mix(GLOW.2, DEEP.2),
    ))
}

/// Columns of the large wordmark: each pixel is `2 * scale` columns by `scale` rows.
pub fn width(scale: u16) -> u16 {
    WIDTH * 2 * scale
}

/// Rows of the large wordmark: the plume row, then 4 pixel rows.
pub fn height(scale: u16) -> u16 {
    1 + 4 * scale
}

pub fn large(scale: u16) -> Vec<Line<'static>> {
    let cols = usize::from(2 * scale);
    let at = PLUME_COL * cols + cols / 2;
    let mut lines = vec![Line::from(vec![
        Span::raw(" ".repeat(at)),
        Span::styled(PLUME.to_string(), Style::new().fg(RED).bold()),
        Span::raw(" ".repeat(usize::from(width(scale)) - at - 1)),
    ])];
    let last = f32::from(WIDTH - 1);
    for (p, row) in pixels().iter().enumerate() {
        let spans: Vec<Span<'static>> = row
            .iter()
            .enumerate()
            .map(|(c, &on)| {
                if on {
                    let t = (c as f32 / last + p as f32 / 3.0) / 2.0;
                    Span::styled("█".repeat(cols), shade(t))
                } else {
                    Span::raw(" ".repeat(cols))
                }
            })
            .collect();
        for _ in 0..scale {
            lines.push(Line::from(spans.clone()));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn the_pixels_are_the_png_grid() {
        let want = [
            "### ### ### ### ###",
            ".#. #.. #.# .#. #..",
            ".#. #.# ##. .#. ..#",
            "### ### #.# ### ###",
        ];
        let got: Vec<String> = pixels()
            .iter()
            .map(|row| {
                row.iter()
                    .enumerate()
                    .map(|(c, &on)| match (on, (c + 1) % 4 == 0) {
                        (false, true) => ' ',
                        (true, true) => '!',
                        (true, _) => '#',
                        (false, _) => '.',
                    })
                    .collect()
            })
            .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn the_large_wordmark_keeps_the_shape_and_puts_the_red_plume_over_the_g() {
        for scale in [1u16, 2] {
            let lines = large(scale);
            assert_eq!(lines.len(), usize::from(height(scale)));
            let rows = text(&lines);
            assert!(
                rows.iter()
                    .all(|r| r.chars().count() == usize::from(width(scale)))
            );
            let px = pixels();
            for (p, row) in px.iter().enumerate() {
                for (c, &on) in row.iter().enumerate() {
                    let cell = rows[1 + p * usize::from(scale)]
                        .chars()
                        .nth(c * usize::from(2 * scale))
                        .unwrap();
                    assert_eq!(cell == '█', on, "pixel {p},{c} at scale {scale}");
                }
            }
            let g = 4 * usize::from(2 * scale);
            let plume = rows[0].chars().position(|ch| ch == PLUME).unwrap();
            assert!((g..g + 3 * usize::from(2 * scale)).contains(&plume));
            let span = lines[0].spans.iter().find(|s| s.content.contains(PLUME));
            assert_eq!(span.unwrap().style.fg, Some(RED));
        }
    }
}
