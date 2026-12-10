//! The colour roles of the IGRIS palette. Screens ask for a role, never for a colour, so truecolor,
//! 16 colours and no colour all stay in step. Colour supports the hierarchy and never carries it.
//!
//! The colours come from the character art: the lavender armour (`GLOW`, `SHEEN`), the violet glow of the
//! eyes (`VIOLET` for keys and calls to action, `ACCENT` for the deep end of a gradient), the crimson of the
//! cape (`RED`, your action) and the cool shadow (`GUIDE`). Pure black behind, so they stand out.

use super::theme::{ColorDepth, Theme};
use ratatui::style::{Color, Modifier, Style};

/// The cape of the art: the wordmark plume. Text uses `RED_TEXT`.
pub const RED: (u8, u8, u8) = (0xff, 0x30, 0x38);
/// Red text (your action, failure). The same hue as `RED`, lifted so that it keeps the 5.7:1 that
/// decision 0017 records on black on `SURFACE`, `RAISED` and `HOVER` too (`RED` itself falls to 4.9:1 on
/// `HOVER`).
const RED_TEXT: (u8, u8, u8) = (0xff, 0x58, 0x60);
pub const VIOLET: (u8, u8, u8) = (0xb0, 0x8c, 0xff);
pub const ACCENT: (u8, u8, u8) = (0x6a, 0x3d, 0xf0);
pub const GUIDE: (u8, u8, u8) = (0x6f, 0xa8, 0xff);
/// Ready, done, added: a soft mint, so success never looks like plain text.
pub const OK: (u8, u8, u8) = (0x8e, 0xf0, 0xc4);
/// The backdrop of the app in truecolor: pure black, whatever the terminal's own background is.
pub const BG: (u8, u8, u8) = (0x00, 0x00, 0x00);
/// Plain text on that backdrop: the lavender white of the armour.
const TEXT: (u8, u8, u8) = (0xe6, 0xe1, 0xf2);
pub const GUIDE_GLOW: (u8, u8, u8) = (0xbc, 0xd6, 0xff);
pub const GLOW: (u8, u8, u8) = (0xee, 0xe5, 0xff);
/// Secondary text. Lightened from `#8d88a8` (decision 0017) so that it keeps 6.2:1 on `SURFACE`, `RAISED`
/// and `HOVER`.
const DIM: (u8, u8, u8) = (0x9c, 0x97, 0xb6);
const BORDER: (u8, u8, u8) = (0x3a, 0x35, 0x52);
const HOVER: (u8, u8, u8) = (0x1a, 0x15, 0x27);
/// The fill of panels, cards and dialogs in truecolor: 4 % of the way from black to `TEXT`. Black
/// stays the window. Decision 0022.
pub const SURFACE: (u8, u8, u8) = (0x09, 0x09, 0x0a);
/// The fill of the selected row in truecolor: 8 % of the way from black to `TEXT`.
pub const RAISED: (u8, u8, u8) = (0x12, 0x12, 0x13);
const INK: (u8, u8, u8) = (0x08, 0x04, 0x0f);
/// The bright band of a sheen (wordmark and progress bar).
pub const SHEEN: (u8, u8, u8) = (0xfa, 0xf7, 0xff);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Text,
    /// Secondary text: details, labels in hints.
    Dim,
    Link,
    /// Ready, done, added.
    Ok,
    /// Your action: needs a step, the current step, removed.
    Bad,
    Optional,
    Info,
    Border,
    BorderFocus,
    /// A key in a hint.
    Key,
    Hover,
    /// A panel, card or dialog: a shade above the black window. Truecolor only; below it the region is
    /// told apart by `Border` rules and the style is plain.
    Surface,
    /// The selected row or the focused field: a shade above `Surface`, with the `▎` stripe. Truecolor
    /// only; below it the style is bold, and the caller adds the `>` marker. Shade is never the only cue.
    Raised,
    /// The primary button: dark text on the violet.
    Primary,
    /// The one call to action of a chain question: bold violet text, no rectangle. The chain
    /// draws a glint over it when motion is on.
    Cta,
    /// The guidance box (what to do next): periwinkle from the cool shadows of the reference art,
    /// apart from the violet of keys and the call to action.
    Guide,
}

pub fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    Color::Rgb(r, g, b)
}

impl Theme {
    /// Black behind everything and lavender-white text, in truecolor only: the colours of the theme are
    /// tuned for black, so the app brings its own instead of trusting the terminal's. Other depths keep
    /// the terminal's colours.
    pub fn backdrop(&self) -> Style {
        match self.depth {
            ColorDepth::True => Style::new().fg(rgb(TEXT)).bg(rgb(BG)),
            _ => Style::new(),
        }
    }

    pub fn style(&self, role: Role) -> Style {
        let fg = |c| Style::new().fg(rgb(c));
        let dim = Style::new().add_modifier(Modifier::DIM);
        match (self.depth, role) {
            (_, Role::Text) => Style::new(),
            (ColorDepth::True, Role::Dim | Role::Optional) => fg(DIM),
            (_, Role::Dim | Role::Optional) => dim,
            (ColorDepth::True, Role::Link | Role::Key | Role::Info | Role::BorderFocus) => {
                fg(VIOLET)
            }
            (ColorDepth::Ansi16, Role::Link | Role::Key | Role::Info | Role::BorderFocus) => {
                Style::new().fg(Color::LightMagenta)
            }
            (ColorDepth::None, Role::Link | Role::Key | Role::Info | Role::BorderFocus) => {
                Style::new()
            }
            (ColorDepth::True, Role::Ok) => fg(OK),
            (ColorDepth::Ansi16, Role::Ok) => Style::new().fg(Color::LightGreen),
            (ColorDepth::None, Role::Ok) => Style::new(),
            (ColorDepth::True, Role::Bad) => fg(RED_TEXT),
            (ColorDepth::Ansi16, Role::Bad) => Style::new().fg(Color::Red),
            (ColorDepth::None, Role::Bad) => Style::new().add_modifier(Modifier::BOLD),
            (ColorDepth::True, Role::Border) => fg(BORDER),
            (_, Role::Border) => dim,
            (ColorDepth::True, Role::Hover) => Style::new().bg(rgb(HOVER)),
            (_, Role::Hover) => Style::new().add_modifier(Modifier::BOLD),
            (ColorDepth::True, Role::Surface) => Style::new().bg(rgb(SURFACE)),
            (_, Role::Surface) => Style::new(),
            (ColorDepth::True, Role::Raised) => Style::new().bg(rgb(RAISED)),
            (_, Role::Raised) => Style::new().add_modifier(Modifier::BOLD),
            (ColorDepth::True, Role::Primary) => Style::new()
                .fg(rgb(INK))
                .bg(rgb(VIOLET))
                .add_modifier(Modifier::BOLD),
            (ColorDepth::Ansi16, Role::Primary) => Style::new()
                .fg(Color::Black)
                .bg(Color::LightMagenta)
                .add_modifier(Modifier::BOLD),
            (ColorDepth::None, Role::Primary) => {
                Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
            }
            (ColorDepth::True, Role::Cta) => fg(VIOLET).add_modifier(Modifier::BOLD),
            (ColorDepth::Ansi16, Role::Cta) => Style::new()
                .fg(Color::LightMagenta)
                .add_modifier(Modifier::BOLD),
            (ColorDepth::None, Role::Cta) => {
                Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            }
            (ColorDepth::True, Role::Guide) => fg(GUIDE),
            (ColorDepth::Ansi16, Role::Guide) => Style::new().fg(Color::LightBlue),
            (ColorDepth::None, Role::Guide) => Style::new().add_modifier(Modifier::BOLD),
        }
    }
}

#[cfg(test)]
/// WCAG contrast ratio of two colours.
pub fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let lum = |(r, g, b): (u8, u8, u8)| {
        let c = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * c(r) + 0.7152 * c(g) + 0.0722 * c(b)
    };
    let (a, b) = (lum(a), lum(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::theme::Glyphs;

    fn t(depth: ColorDepth) -> Theme {
        Theme {
            depth,
            glyphs: Glyphs::Unicode,
            motion: false,
        }
    }

    #[test]
    fn needs_a_step_is_the_text_red_in_truecolor_red_in_16_colours_and_bold_without_colour() {
        assert_eq!(
            t(ColorDepth::True).style(Role::Bad).fg,
            Some(Color::Rgb(0xff, 0x58, 0x60))
        );
        assert_eq!(t(ColorDepth::Ansi16).style(Role::Bad).fg, Some(Color::Red));
        let none = t(ColorDepth::None).style(Role::Bad);
        assert_eq!(none.fg, None);
        assert!(
            none.add_modifier.contains(Modifier::BOLD),
            "still stands out"
        );
    }

    #[test]
    fn the_guidance_box_is_periwinkle_light_blue_in_16_colours_and_bold_without_colour() {
        assert_eq!(
            t(ColorDepth::True).style(Role::Guide).fg,
            Some(Color::Rgb(0x6f, 0xa8, 0xff))
        );
        assert_eq!(
            t(ColorDepth::Ansi16).style(Role::Guide).fg,
            Some(Color::LightBlue)
        );
        let none = t(ColorDepth::None).style(Role::Guide);
        assert_eq!(none.fg, None);
        assert!(none.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn ready_is_a_mint_that_differs_from_plain_text_and_from_the_armour_lavender() {
        let ok = t(ColorDepth::True).style(Role::Ok).fg;
        assert_eq!(ok, Some(Color::Rgb(0x8e, 0xf0, 0xc4)));
        assert_ne!(ok, Some(rgb(GLOW)));
        assert_eq!(
            t(ColorDepth::Ansi16).style(Role::Ok).fg,
            Some(Color::LightGreen)
        );
    }

    #[test]
    fn the_backdrop_is_black_with_lavender_white_text_in_truecolor_only() {
        let b = t(ColorDepth::True).backdrop();
        assert_eq!(b.bg, Some(Color::Rgb(0, 0, 0)));
        assert_eq!(b.fg, Some(Color::Rgb(0xe6, 0xe1, 0xf2)));
        for d in [ColorDepth::Ansi16, ColorDepth::None] {
            assert_eq!(t(d).backdrop(), Style::new(), "{d:?}");
        }
    }

    #[test]
    fn secondary_text_is_the_dim_tone_or_the_dim_attribute() {
        assert_eq!(
            t(ColorDepth::True).style(Role::Dim).fg,
            Some(Color::Rgb(0x9c, 0x97, 0xb6))
        );
        for d in [ColorDepth::Ansi16, ColorDepth::None] {
            let s = t(d).style(Role::Dim);
            assert_eq!(s.fg, None);
            assert!(s.add_modifier.contains(Modifier::DIM));
        }
    }

    #[test]
    fn no_colour_means_no_colour_on_any_role() {
        for role in [
            Role::Text,
            Role::Dim,
            Role::Link,
            Role::Ok,
            Role::Bad,
            Role::Optional,
            Role::Info,
            Role::Border,
            Role::BorderFocus,
            Role::Key,
            Role::Hover,
            Role::Surface,
            Role::Raised,
            Role::Primary,
            Role::Cta,
        ] {
            let s = t(ColorDepth::None).style(role);
            assert!(s.fg.is_none() && s.bg.is_none(), "{role:?}: {s:?}");
        }
    }

    #[test]
    fn the_primary_button_is_dark_text_on_the_violet_and_hover_only_tints_in_truecolor() {
        let s = t(ColorDepth::True).style(Role::Primary);
        assert_eq!(s.bg, Some(Color::Rgb(0xb0, 0x8c, 0xff)));
        assert_eq!(s.fg, Some(Color::Rgb(0x08, 0x04, 0x0f)));
        assert!(s.add_modifier.contains(Modifier::BOLD));
        let s = t(ColorDepth::Ansi16).style(Role::Primary);
        assert_eq!(
            (s.fg, s.bg),
            (Some(Color::Black), Some(Color::LightMagenta))
        );
        assert!(
            t(ColorDepth::None)
                .style(Role::Primary)
                .add_modifier
                .contains(Modifier::REVERSED | Modifier::BOLD)
        );
        assert_eq!(
            t(ColorDepth::True).style(Role::Hover).bg,
            Some(Color::Rgb(0x1a, 0x15, 0x27))
        );
        assert_eq!(t(ColorDepth::Ansi16).style(Role::Hover).bg, None);
    }

    #[test]
    fn the_call_to_action_is_bold_violet_text_with_no_rectangle_and_underlined_without_colour() {
        let s = t(ColorDepth::True).style(Role::Cta);
        assert_eq!(s.fg, Some(Color::Rgb(0xb0, 0x8c, 0xff)));
        assert_eq!(s.bg, None);
        assert!(s.add_modifier.contains(Modifier::BOLD));
        let s = t(ColorDepth::Ansi16).style(Role::Cta);
        assert_eq!((s.fg, s.bg), (Some(Color::LightMagenta), None));
        assert!(s.add_modifier.contains(Modifier::BOLD));
        let s = t(ColorDepth::None).style(Role::Cta);
        assert!(
            s.add_modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)
        );
    }

    #[test]
    fn the_two_shades_are_a_few_percent_from_black_toward_the_text_colour_and_only_in_truecolor() {
        let tc = t(ColorDepth::True);
        let (surface, raised) = (tc.style(Role::Surface), tc.style(Role::Raised));
        assert_eq!(
            surface.bg,
            Some(Color::Rgb(SURFACE.0, SURFACE.1, SURFACE.2))
        );
        assert_eq!(raised.bg, Some(Color::Rgb(RAISED.0, RAISED.1, RAISED.2)));
        // Black stays the window; each shade is lighter than the one below it and at most 10 % of the
        // way to the text colour. Hover (a violet tint) stays the strongest of the three fills.
        for (lower, upper) in [(BG, SURFACE), (SURFACE, RAISED), (RAISED, HOVER)] {
            assert!(
                lum_sum(lower) < lum_sum(upper),
                "{lower:?} is not below {upper:?}"
            );
        }
        for (shade, text) in [(SURFACE, TEXT), (RAISED, TEXT)] {
            assert!(shade.0 <= text.0 / 10 && shade.1 <= text.1 / 10 && shade.2 <= text.2 / 10);
        }
        // Below truecolor there is no shade at all: no background colour on either role.
        for d in [ColorDepth::Ansi16, ColorDepth::None] {
            for role in [Role::Surface, Role::Raised] {
                let s = t(d).style(role);
                assert!(s.fg.is_none() && s.bg.is_none(), "{d:?} {role:?}: {s:?}");
            }
            // The selected row is bold there, a panel is plain: shade is never the only cue.
            assert!(
                t(d).style(Role::Raised)
                    .add_modifier
                    .contains(Modifier::BOLD)
            );
            assert_eq!(t(d).style(Role::Surface), Style::new());
        }
        assert!(!raised.add_modifier.contains(Modifier::BOLD));
    }

    fn lum_sum((r, g, b): (u8, u8, u8)) -> u32 {
        u32::from(r) + u32::from(g) + u32::from(b)
    }

    /// The foreground a role draws with in truecolor; a role without one uses the backdrop's text colour.
    fn fg_of(role: Role) -> (u8, u8, u8) {
        let tc = t(ColorDepth::True);
        match tc.style(role).fg.or(tc.backdrop().fg) {
            Some(Color::Rgb(r, g, b)) => (r, g, b),
            other => panic!("{role:?} has no RGB text colour: {other:?}"),
        }
    }

    fn bg_of(role: Role) -> (u8, u8, u8) {
        match t(ColorDepth::True).style(role).bg {
            Some(Color::Rgb(r, g, b)) => (r, g, b),
            other => panic!("{role:?} has no RGB fill: {other:?}"),
        }
    }

    /// The lowest ratio of a text role on black that decision 0017 records: `DIM` 6.2:1 and `RED`
    /// 5.7:1. Decision 0022 says the same holds on every fill a role is drawn on, so a role never
    /// reads worse than it did on black. The other roles were recorded higher; they keep at least the
    /// `DIM` bar.
    fn floor_of(role: Role) -> f64 {
        match role {
            Role::Bad => 5.7,
            _ => 6.2,
        }
    }

    #[test]
    fn every_text_role_keeps_its_0017_contrast_on_black_surface_raised_and_hover() {
        let fills = [
            ("black", BG),
            ("Surface", bg_of(Role::Surface)),
            ("Raised", bg_of(Role::Raised)),
            ("Hover", bg_of(Role::Hover)),
        ];
        let roles = [
            Role::Text,
            Role::Dim,
            Role::Optional,
            Role::Link,
            Role::Info,
            Role::Key,
            Role::Ok,
            Role::Bad,
            Role::Guide,
            Role::Cta,
        ];
        for role in roles {
            for (name, bg) in fills {
                let ratio = contrast(fg_of(role), bg);
                assert!(
                    ratio >= floor_of(role),
                    "{role:?} on {name}: {ratio:.2}:1 < {}:1",
                    floor_of(role)
                );
            }
        }
        // The brand colours of the art (the glow of the wordmark) are text too.
        for bg in fills {
            assert!(contrast(GLOW, bg.1) >= 6.2, "GLOW on {}", bg.0);
        }
        // ACCENT and BORDER are frames and gradients, never text.
    }

    #[test]
    fn the_plume_keeps_its_colour_and_text_red_is_the_same_hue() {
        // The wordmark plume stays the cape colour of the art; only the text red is lifted.
        let (pr, pg, pb) = RED;
        let (tr, tg, tb) = fg_of(Role::Bad);
        assert!(contrast(RED, BG) >= 5.7, "the plume on black");
        assert!(
            tr >= pr && tg >= pg && tb >= pb,
            "lighter, not another colour"
        );
        // Hue: red stays dominant, and green and blue stay within 12 steps of each other.
        assert!(tr == 0xff && tg.abs_diff(tb) <= 12, "{:?}", (tr, tg, tb));
    }

    #[test]
    fn violet_text_and_the_dark_text_on_a_violet_button_both_have_enough_contrast() {
        assert!(contrast(VIOLET, INK) >= 4.5);
    }
}
