//! The IGRIS wordmark of `docs/preview/wordmark.png`: block-pixel letters with a violet gradient.
//! The two half-block rows are the source; the screen's version and the PNG come from the same
//! pixels, so they can't drift apart. The PNG's red plume isn't drawn on screen: red is the
//! screens' attention colour, so a red mark on an idle Home would read as an alert.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

pub const ROWS: [&str; 2] = ["▀█▀ █▀▀ █▀█ ▀█▀ █▀▀", "▄█▄ █▄█ █▀▄ ▄█▄ ▄▄█"];
pub const WIDTH: u16 = 19;
/// The PNG's colours: light violet at the top left to deep violet at the bottom right.
const GLOW: (u8, u8, u8) = (0xb9, 0xa4, 0xff);
const DEEP: (u8, u8, u8) = (0x6a, 0x3d, 0xf0);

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

/// The screen's wordmark, 38 columns by 4 rows: each pixel 2 columns by 1 row (cells are about
/// twice as tall as wide, so the pixels stay square).
pub fn compact() -> Vec<Line<'static>> {
    let last = f32::from(WIDTH - 1);
    pixels()
        .iter()
        .enumerate()
        .map(|(p, row)| {
            Line::from(
                row.iter()
                    .enumerate()
                    .map(|(c, &on)| {
                        if on {
                            let t = (c as f32 / last + p as f32 / 3.0) / 2.0;
                            Span::styled("██", shade(t))
                        } else {
                            Span::raw("  ")
                        }
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPACT: (u16, u16) = (WIDTH * 2, 4);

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
    fn the_compact_wordmark_is_the_png_grid_two_columns_a_pixel_with_the_gradient() {
        let lines = compact();
        assert_eq!(lines.len(), usize::from(COMPACT.1));
        let rows = text(&lines);
        assert!(
            rows.iter()
                .all(|r| r.chars().count() == usize::from(COMPACT.0))
        );
        for (p, row) in pixels().iter().enumerate() {
            for (c, &on) in row.iter().enumerate() {
                assert_eq!(rows[p].chars().nth(2 * c) == Some('█'), on, "pixel {p},{c}");
            }
        }
        let fg = |l: &Line, i: usize| l.spans[i].style.fg;
        assert_eq!(fg(&lines[0], 0), Some(Color::Rgb(GLOW.0, GLOW.1, GLOW.2)));
        assert_eq!(fg(&lines[3], 18), Some(Color::Rgb(DEEP.0, DEEP.1, DEEP.2)));
    }
}
