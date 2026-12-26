//! The dark theme: slate surfaces, and one accent for what is active.

use iced::theme::Palette;
use iced::widget::{button, container, progress_bar, text_input};
use iced::{Border, Color, Theme, border, color};
use std::sync::LazyLock;

pub const ACCENT: Color = color!(0xf5b13d);
pub const MUTED: Color = color!(0x98a2b3);
pub const SUCCESS: Color = color!(0x5cc98b);
pub const DANGER: Color = color!(0xf07178);
pub const KOMGA: Color = color!(0x6fb3f2);
const TEXT: Color = color!(0xe6e9ef);
const BACKGROUND: Color = color!(0x13161b);
/// Text of a button that does nothing now: dim, but legible
const DISABLED: Color = color!(0x737e90);
const SURFACE: Color = color!(0x1b1f26);
const RAISED: Color = color!(0x252b35);
const LINE: Color = color!(0x303845);
const ON_ACCENT: Color = color!(0x1a1408);

pub fn theme() -> Theme {
    static THEME: LazyLock<Theme> = LazyLock::new(|| {
        let palette =
            Palette { background: BACKGROUND, text: TEXT, primary: ACCENT, success: SUCCESS, warning: ACCENT, danger: DANGER };
        Theme::custom("Baxter", palette)
    });
    THEME.clone()
}

fn outline(color: Color) -> Border {
    border::rounded(8).width(1).color(color)
}

fn filled(background: Color, text_color: Color, line: Color) -> button::Style {
    button::Style { background: Some(background.into()), text_color, border: outline(line), ..button::Style::default() }
}

/// The active one of a row of views is raised, which leaves the accent to the feeds
pub fn nav(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| match status {
        _ if active => filled(RAISED, TEXT, LINE),
        button::Status::Hovered | button::Status::Pressed => filled(Color::TRANSPARENT, TEXT, LINE),
        _ => filled(Color::TRANSPARENT, MUTED, Color::TRANSPARENT),
    }
}

/// Opens and closes a part of the view. In the accent's color if something in it is set.
pub fn toggle(open: bool, set: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let line = if hovered { MUTED } else { LINE };
        let (text, line) = if set { (ACCENT, ACCENT) } else { (TEXT, line) };
        filled(if open || hovered { RAISED } else { SURFACE }, text, line)
    }
}

/// The active one of a row of feeds stands out
pub fn tab(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| match status {
        _ if active => filled(ACCENT, ON_ACCENT, ACCENT),
        button::Status::Hovered | button::Status::Pressed => filled(RAISED, TEXT, LINE),
        _ => filled(Color::TRANSPARENT, MUTED, Color::TRANSPARENT),
    }
}

pub fn primary(_: &Theme, status: button::Status) -> button::Style {
    match status {
        button::Status::Active => filled(ACCENT, ON_ACCENT, ACCENT),
        button::Status::Hovered | button::Status::Pressed => filled(color!(0xffc865), ON_ACCENT, ACCENT),
        button::Status::Disabled => filled(RAISED, MUTED, LINE),
    }
}

pub fn secondary(_: &Theme, status: button::Status) -> button::Style {
    match status {
        button::Status::Active => filled(RAISED, TEXT, LINE),
        button::Status::Hovered | button::Status::Pressed => filled(RAISED, TEXT, MUTED),
        button::Status::Disabled => filled(BACKGROUND, DISABLED, LINE),
    }
}

/// A comic of the grid, all of which can be pressed
pub fn card(_: &Theme, status: button::Status) -> button::Style {
    match status {
        button::Status::Hovered | button::Status::Pressed => filled(RAISED, TEXT, ACCENT),
        _ => filled(SURFACE, TEXT, LINE),
    }
}

pub fn panel(_: &Theme) -> container::Style {
    container::Style::default().background(SURFACE).border(outline(LINE))
}

/// Where a cover is still to appear, on the surface around it
pub fn placeholder(_: &Theme) -> container::Style {
    container::Style::default().border(border::rounded(6).width(1).color(LINE)).color(MUTED)
}

pub fn bar(_: &Theme) -> container::Style {
    container::Style::default().background(SURFACE)
}

pub fn error_bar(_: &Theme) -> container::Style {
    container::Style::default().background(color!(0x3a1f24)).color(color!(0xffc9cd))
}

pub fn success_bar(_: &Theme) -> container::Style {
    container::Style::default().background(color!(0x1b3328)).color(color!(0xb9ecd0))
}

/// A small mark next to a label
pub fn dot(_: &Theme) -> container::Style {
    container::Style::default().background(ACCENT).border(border::rounded(4))
}

/// An overlay that hides all behind it
pub fn page(_: &Theme) -> container::Style {
    container::Style::default().background(BACKGROUND)
}

/// Over the page behind an overlay
pub fn scrim(_: &Theme) -> container::Style {
    container::Style::default().background(Color { a: 0.75, ..Color::BLACK })
}

pub fn badge(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style::default().background(BACKGROUND).color(color).border(border::rounded(5).width(1).color(color))
}

pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    let line = match status {
        text_input::Status::Focused { .. } => ACCENT,
        text_input::Status::Hovered => MUTED,
        _ => LINE,
    };
    text_input::Style {
        background: BACKGROUND.into(),
        border: outline(line),
        icon: MUTED,
        placeholder: MUTED,
        value: TEXT,
        selection: Color { a: 0.35, ..ACCENT },
    }
}

pub fn progress(_: &Theme) -> progress_bar::Style {
    progress_bar::Style { background: RAISED.into(), bar: ACCENT.into(), border: border::rounded(4) }
}
