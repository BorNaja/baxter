//! The colors of every theme, and how the widgets use them. The views name no colors: the
//! style functions here look them up from the theme that is drawn with.

use crate::config::ThemeName;
use iced::overlay::menu;
use iced::theme::palette::{Extended, Pair};
use iced::theme::{self, Base, Mode};
use iced::widget::{Container, Row, button, checkbox, container, pick_list, progress_bar, row, space, text, text_input};
use iced::{Border, Color, Fill, Shadow, Theme, border, color};
use std::sync::LazyLock;

/// The spacing scale, in pixels: also for the padding of whatever is no control
pub const XXS: f32 = 2.0;
pub const XS: f32 = 4.0;
pub const S: f32 = 8.0;
pub const M: f32 = 12.0;
pub const L: f32 = 16.0;
pub const XL: f32 = 20.0;

/// The padding of buttons, inputs and lists, which makes them equally high
pub const CONTROL: [f32; 2] = [6.0, M];
/// The same in a [`group`], whose own padding is the rest
pub const SEGMENT: [f32; 2] = [XS, M];
/// The buttons of a dialog
pub const LARGE: [f32; 2] = [S, L];
pub const BADGE: [f32; 2] = [XXS, S];

/// Hints, facts and badges
pub const CAPTION: f32 = 12.0;
/// Buttons, inputs and notes
pub const LABEL: f32 = 13.0;
/// Titles of comics and names of settings, and what is read as text
pub const BODY: f32 = 14.0;
/// Titles of cards and dialogs, and numbers that stand out
pub const HEADING: f32 = 16.0;
/// The name of the app, and the comic of a dialog
pub const TITLE: f32 = 20.0;

/// The corners of controls, cards and dialogs
const RADIUS: f32 = 8.0;
/// Those of what is small or in a card: covers, badges, bars and boxes to tick
pub const RADIUS_SMALL: f32 = 4.0;

struct Palette {
    window: Color,
    /// Bars at the edges of the window
    surface: Color,
    card: Color,
    /// Dialogs and tooltips
    elevated: Color,
    /// What is active or hovered, and buttons
    raised: Color,
    border: Color,
    text: Color,
    /// Labels of tabs that are not active
    text_secondary: Color,
    text_muted: Color,
    accent: Color,
    accent_hover: Color,
    on_accent: Color,
    success: Color,
    warning: Color,
    danger: Color,
    success_bar: Color,
    on_success_bar: Color,
    error_bar: Color,
    on_error_bar: Color,
    local: Color,
    komga: Color,
    /// What is done to a download once it is there: its label, and its bar
    processing: Color,
    processing_bar: Color,
    /// A button that does nothing now: dim, but legible
    disabled: Color,
    on_disabled: Color,
    /// Also switches that are off, and the frames of checkboxes
    scrollbar: Color,
    selection: Color,
}

/// Charcoal surfaces, and one accent for what is active
const DARK: Palette = Palette {
    window: color!(0x101012),
    surface: color!(0x16161a),
    card: color!(0x16161a),
    elevated: color!(0x1c1c21),
    raised: color!(0x25252b),
    border: color!(0x28282e),
    text: color!(0xececf0),
    text_secondary: color!(0x9c9ca8),
    text_muted: color!(0x9c9ca8),
    accent: color!(0xffb800),
    accent_hover: color!(0xffca45),
    on_accent: color!(0x1a1408),
    success: color!(0x5cc98b),
    warning: color!(0xffb800),
    danger: color!(0xf07178),
    success_bar: color!(0x1b3328),
    on_success_bar: color!(0xb9ecd0),
    error_bar: color!(0x3a1f24),
    on_error_bar: color!(0xffc9cd),
    local: color!(0x5cc98b),
    komga: color!(0x6fb3f2),
    processing: color!(0xb794f6),
    processing_bar: color!(0x2fb8b0),
    disabled: color!(0x101012),
    on_disabled: color!(0x77777f),
    scrollbar: color!(0x4e4e58),
    selection: color!(0xffb800, 0.35),
};

/// The same on white. The accent is darker, to be read as text too.
const LIGHT: Palette = Palette {
    window: color!(0xf3f5f8),
    surface: color!(0xffffff),
    card: color!(0xffffff),
    elevated: color!(0xffffff),
    raised: color!(0xe4e8ef),
    border: color!(0xb9c1ce),
    text: color!(0x1a1f29),
    text_secondary: color!(0x434d5e),
    text_muted: color!(0x596273),
    accent: color!(0x8f5200),
    accent_hover: color!(0x744200),
    on_accent: color!(0xffffff),
    success: color!(0x1b7543),
    warning: color!(0x8f5200),
    danger: color!(0xbb2c37),
    success_bar: color!(0xdcf2e5),
    on_success_bar: color!(0x14512f),
    error_bar: color!(0xfbe3e5),
    on_error_bar: color!(0x851c26),
    local: color!(0x1b7543),
    komga: color!(0x1c5fa5),
    processing: color!(0x6a3fb0),
    processing_bar: color!(0x0f7a74),
    disabled: color!(0xeef1f5),
    on_disabled: color!(0x6a7484),
    scrollbar: color!(0x838d9e),
    selection: color!(0x8f5200, 0.25),
};

/// A preset of rustcomic. Those have no background, as that is the terminal's; `window` and
/// `card` are from the color scheme of that name.
struct Preset {
    window: Color,
    card: Color,
    /// Its `highlight_bg`
    raised: Color,
    border: Color,
    text: Color,
    muted: Color,
    accent: Color,
    accent_alt: Color,
    success: Color,
    warning: Color,
    danger: Color,
}

const fn ported(p: Preset) -> Palette {
    Palette {
        window: p.window,
        surface: p.card,
        card: p.card,
        elevated: p.card,
        raised: p.raised,
        border: p.border,
        text: p.text,
        text_secondary: mix(p.text, p.muted, 0.5),
        text_muted: p.muted,
        accent: p.accent,
        accent_hover: mix(p.accent, p.text, 0.75),
        on_accent: p.window,
        success: p.success,
        warning: p.warning,
        danger: p.danger,
        success_bar: mix(p.success, p.window, 0.2),
        on_success_bar: p.text,
        error_bar: mix(p.danger, p.window, 0.2),
        on_error_bar: p.text,
        // As its badges are
        local: p.accent_alt,
        komga: p.accent,
        processing: p.accent_alt,
        processing_bar: p.accent_alt,
        disabled: p.window,
        on_disabled: mix(p.muted, p.window, 0.85),
        scrollbar: mix(p.muted, p.border, 0.5),
        selection: Color { a: 0.35, ..p.accent },
    }
}

/// `part` of `a`, and the rest of `b`
const fn mix(a: Color, b: Color, part: f32) -> Color {
    let rest = 1.0 - part;
    Color { r: a.r * part + b.r * rest, g: a.g * part + b.g * rest, b: a.b * part + b.b * rest, a: 1.0 }
}

/// Mocha
const CATPPUCCIN: Palette = ported(Preset {
    window: color!(0x181825),
    card: color!(0x1e1e2e),
    raised: color!(0x313244),
    border: color!(0x585b70),
    text: color!(0xcdd6f4),
    muted: color!(0x9399b2),
    accent: color!(0x89b4fa),
    accent_alt: color!(0xcba6f7),
    success: color!(0xa6e3a1),
    warning: color!(0xf9e2af),
    danger: color!(0xf38ba8),
});

/// Dark
const GRUVBOX: Palette = ported(Preset {
    window: color!(0x1d2021),
    card: color!(0x282828),
    raised: color!(0x3c3836),
    border: color!(0x665c54),
    text: color!(0xebdbb2),
    muted: color!(0xa89984),
    accent: color!(0xfe8019),
    accent_alt: color!(0xd3869b),
    success: color!(0xb8bb26),
    warning: color!(0xfabd2f),
    danger: color!(0xfb4934),
});

const TOKYO_NIGHT: Palette = ported(Preset {
    window: color!(0x16161e),
    card: color!(0x1a1b26),
    raised: color!(0x292e42),
    border: color!(0x565f89),
    text: color!(0xc0caf5),
    // Lighter than 0x737aa2 of rustcomic, which is too dim for small text
    muted: color!(0x8c93ba),
    accent: color!(0x7aa2f7),
    accent_alt: color!(0xbb9af7),
    success: color!(0x9ece6a),
    warning: color!(0xe0af68),
    danger: color!(0xf7768e),
});

const NORD: Palette = ported(Preset {
    window: color!(0x272c36),
    card: color!(0x2e3440),
    raised: color!(0x3b4252),
    border: color!(0x4c566a),
    text: color!(0xd8dee9),
    // Lighter than 0x7b88a1 and 0xbf616a of rustcomic, which are too dim for small text
    muted: color!(0x9aa6bb),
    accent: color!(0x88c0d0),
    accent_alt: color!(0xb48ead),
    success: color!(0xa3be8c),
    warning: color!(0xd08770),
    danger: color!(0xda858d),
});

/// Main, with the pine and overlay of Moon
const ROSE_PINE: Palette = ported(Preset {
    window: color!(0x191724),
    card: color!(0x1f1d2e),
    raised: color!(0x393552),
    border: color!(0x524f67),
    text: color!(0xe0def4),
    muted: color!(0x908caa),
    accent: color!(0x9ccfd8),
    accent_alt: color!(0xc4a7e7),
    success: color!(0x3e8fb0),
    warning: color!(0xf6c177),
    danger: color!(0xeb6f92),
});

const DRACULA: Palette = ported(Preset {
    window: color!(0x21222c),
    card: color!(0x282a36),
    raised: color!(0x44475a),
    border: color!(0x6272a4),
    text: color!(0xf8f8f2),
    // Lighter than 0x6272a4 of rustcomic, which is too dim for small text
    muted: color!(0x9aa6cf),
    accent: color!(0x8be9fd),
    accent_alt: color!(0xbd93f9),
    success: color!(0x50fa7b),
    warning: color!(0xf1fa8c),
    danger: color!(0xff5555),
});

/// Crimson, gold and cream
const SILVER_AGE: Palette = ported(Preset {
    window: color!(0x1c1412),
    card: color!(0x261b18),
    raised: color!(0x4a2c2a),
    border: color!(0x6e5f4b),
    text: color!(0xf5e6c8),
    muted: color!(0xa8977a),
    accent: color!(0xe0455a),
    accent_alt: color!(0xe8a87c),
    success: color!(0x8fb573),
    warning: color!(0xf0a03c),
    danger: color!(0xff6b4a),
});

/// Grays and one red
const HALFTONE: Palette = ported(Preset {
    window: color!(0x141414),
    card: color!(0x1e1e1e),
    raised: color!(0x3a3a3a),
    border: color!(0x5c5c5c),
    text: color!(0xd8d8d8),
    muted: color!(0x8c8c8c),
    accent: color!(0xff2e3e),
    accent_alt: color!(0xb4b4b4),
    success: color!(0xffffff),
    warning: color!(0xc8c8c8),
    danger: color!(0xff2e3e),
});

/// Ink on paper
const NEWSPRINT: Palette = ported(Preset {
    window: color!(0xf3ead7),
    card: color!(0xfaf4e6),
    raised: color!(0xe2d6bf),
    border: color!(0xa39682),
    text: color!(0x2b2520),
    muted: color!(0x6b5f52),
    accent: color!(0x1f4e79),
    accent_alt: color!(0x6a3d6e),
    success: color!(0x2f6b2f),
    warning: color!(0x8a5a00),
    danger: color!(0xa61c1c),
});

fn palette(name: ThemeName) -> &'static Palette {
    match name {
        ThemeName::System | ThemeName::Dark => &DARK,
        ThemeName::Light => &LIGHT,
        ThemeName::Catppuccin => &CATPPUCCIN,
        ThemeName::Gruvbox => &GRUVBOX,
        ThemeName::TokyoNight => &TOKYO_NIGHT,
        ThemeName::Nord => &NORD,
        ThemeName::RosePine => &ROSE_PINE,
        ThemeName::Dracula => &DRACULA,
        ThemeName::SilverAge => &SILVER_AGE,
        ThemeName::Halftone => &HALFTONE,
        ThemeName::Newsprint => &NEWSPRINT,
    }
}

/// What `name` stands for on a desktop that prefers `system`
pub fn resolve(name: ThemeName, system: Mode) -> ThemeName {
    match (name, system) {
        (ThemeName::System, Mode::Light) => ThemeName::Light,
        (ThemeName::System, Mode::Dark | Mode::None) => ThemeName::Dark,
        (name, _) => name,
    }
}

pub fn theme(name: ThemeName) -> Theme {
    static THEMES: LazyLock<[Theme; ThemeName::ALL.len()]> = LazyLock::new(|| ThemeName::ALL.map(build));
    // They are in the order of the enum
    THEMES[name as usize].clone()
}

/// For the widgets that have no style here, iced makes up shades of these
fn build(name: ThemeName) -> Theme {
    let p = palette(name);
    let base = theme::Palette {
        background: p.window,
        text: p.text,
        primary: p.accent,
        success: p.success,
        warning: p.warning,
        danger: p.danger,
    };
    Theme::custom_with_fn(name.label(), base, |base| {
        let mut shades = Extended::generate(base);
        shades.background.weak = Pair { color: p.raised, text: p.text };
        shades.background.strong.color = p.scrollbar;
        shades.background.strongest.color = p.scrollbar;
        shades.primary.base.text = p.on_accent;
        shades.primary.strong = Pair { color: p.accent_hover, text: p.on_accent };
        shades
    })
}

/// The colors that `theme` was made from
fn colors(theme: &Theme) -> &'static Palette {
    palette(ThemeName::ALL.into_iter().find(|name| name.label() == theme.name()).unwrap_or_default())
}

/// The theme behind the pages of a comic: they would look washed out on a light one
pub fn canvas(active: &Theme) -> Theme {
    if active.mode() == Mode::Light { theme(ThemeName::Dark) } else { active.clone() }
}

/// The color of a text
pub type Ink = fn(&Theme) -> text::Style;

pub fn muted(theme: &Theme) -> text::Style {
    text::Style { color: Some(colors(theme).text_muted) }
}

pub fn accent(theme: &Theme) -> text::Style {
    text::Style { color: Some(colors(theme).accent) }
}

pub fn success(theme: &Theme) -> text::Style {
    text::Style { color: Some(colors(theme).success) }
}

pub fn warning(theme: &Theme) -> text::Style {
    text::Style { color: Some(colors(theme).warning) }
}

pub fn danger(theme: &Theme) -> text::Style {
    text::Style { color: Some(colors(theme).danger) }
}

fn outline(color: Color) -> Border {
    border::rounded(RADIUS).width(1).color(color)
}

fn filled(background: Color, text_color: Color, line: Color) -> button::Style {
    button::Style { background: Some(background.into()), text_color, border: outline(line), ..button::Style::default() }
}

/// The active one of a row of views is raised, which leaves the accent to the feeds
pub fn nav(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let p = colors(theme);
        match status {
            _ if active => filled(p.raised, p.text, p.border),
            button::Status::Hovered | button::Status::Pressed => filled(Color::TRANSPARENT, p.text, p.border),
            _ => filled(Color::TRANSPARENT, p.text_secondary, Color::TRANSPARENT),
        }
    }
}

/// Opens and closes a part of the view. In the accent's color if something in it is set.
pub fn toggle(open: bool, set: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let p = colors(theme);
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let line = if hovered { p.text_muted } else { p.border };
        let (text, line) = match (set, open || hovered) {
            (false, _) => (p.text, line),
            // The accent is too faint on the raised ground of some themes
            (true, true) => (p.text, p.accent),
            (true, false) => (p.accent_hover, p.accent),
        };
        filled(if open || hovered { p.raised } else { p.surface }, text, line)
    }
}

/// The active one of a row of feeds stands out
pub fn tab(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let p = colors(theme);
        match status {
            _ if active => filled(p.accent, p.on_accent, p.accent),
            button::Status::Hovered | button::Status::Pressed => filled(p.raised, p.text, p.border),
            _ => filled(Color::TRANSPARENT, p.text_secondary, Color::TRANSPARENT),
        }
    }
}

pub fn primary(theme: &Theme, status: button::Status) -> button::Style {
    let p = colors(theme);
    match status {
        button::Status::Active => filled(p.accent, p.on_accent, p.accent),
        button::Status::Hovered | button::Status::Pressed => filled(p.accent_hover, p.on_accent, p.accent),
        button::Status::Disabled => filled(p.raised, p.text_muted, p.border),
    }
}

pub fn secondary(theme: &Theme, status: button::Status) -> button::Style {
    let p = colors(theme);
    match status {
        button::Status::Active => filled(p.raised, p.text, p.border),
        button::Status::Hovered | button::Status::Pressed => filled(p.raised, p.text, p.text_muted),
        button::Status::Disabled => filled(p.disabled, p.on_disabled, p.border),
    }
}

/// Deletes a lot at once
pub fn destructive(theme: &Theme, status: button::Status) -> button::Style {
    let p = colors(theme);
    match status {
        button::Status::Active => filled(p.danger, p.window, p.danger),
        button::Status::Hovered | button::Status::Pressed => filled(mix(p.danger, p.text, 0.85), p.window, p.danger),
        button::Status::Disabled => secondary(theme, status),
    }
}

/// A line of a menu, on an [`elevated`] ground
pub fn menu_item(theme: &Theme, status: button::Status) -> button::Style {
    let p = colors(theme);
    match status {
        button::Status::Active => filled(p.elevated, p.text, p.elevated),
        button::Status::Hovered | button::Status::Pressed => filled(p.raised, p.text, p.border),
        button::Status::Disabled => filled(p.elevated, p.text_muted, p.elevated),
    }
}

/// The box that is drawn to select comics: what it is filled with, and its frame
pub fn marquee(theme: &Theme) -> (Color, Border) {
    let accent = colors(theme).accent;
    (Color { a: 0.2, ..accent }, border::rounded(RADIUS_SMALL).width(1).color(accent))
}

/// How much of the accent is in the ground of what is selected, so that text is legible on it
const TINT: f32 = 0.12;

/// A comic of the results, all of which can be pressed. Those that are selected are tinted, and the
/// one that is `open` beside them has a thicker frame.
pub fn card(selected: bool, open: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let p = colors(theme);
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        if selected {
            let line = if hovered { p.accent_hover } else { p.accent };
            let mut style = filled(mix(p.accent, p.card, TINT), p.text, line);
            style.border.width = if open { 3.0 } else { 1.0 };
            return style;
        }
        if open {
            let mut style = filled(if hovered { p.raised } else { p.card }, p.text, p.accent);
            style.border.width = 3.0;
            return style;
        }
        if hovered { filled(p.raised, p.text, p.text_muted) } else { filled(p.card, p.text, p.border) }
    }
}

/// What selects a comic, also over its cover
pub fn tick(theme: &Theme, status: checkbox::Status) -> checkbox::Style {
    use checkbox::Status::{Active, Disabled, Hovered};
    let p = colors(theme);
    let (Active { is_checked } | Hovered { is_checked } | Disabled { is_checked }) = status;
    let line = if is_checked || matches!(status, Hovered { .. }) { p.accent } else { p.text_muted };
    checkbox::Style {
        background: if is_checked { p.accent } else { p.window }.into(),
        icon_color: p.on_accent,
        border: border::rounded(RADIUS_SMALL).width(1).color(line),
        text_color: None,
    }
}

/// The lesser texts on such a comic. Muted ones would be too faint on the tint of a selected one.
pub fn on_card(selected: bool) -> Ink {
    if selected { text::default } else { muted }
}

pub fn panel(theme: &Theme) -> container::Style {
    let p = colors(theme);
    container::Style::default().background(p.card).border(outline(p.border))
}

/// What is only shown, on a card. Without a frame, as the card has one.
pub fn inset(theme: &Theme) -> container::Style {
    container::Style::default().background(colors(theme).window).border(border::rounded(RADIUS))
}

/// Around what throws something away, on a card. Its texts are not muted, as those would be too faint on the tint.
pub fn danger_zone(theme: &Theme) -> container::Style {
    let p = colors(theme);
    let line = outline(mix(p.danger, p.card, 0.6));
    container::Style::default().background(mix(p.danger, p.card, TINT)).color(p.text).border(line)
}

/// What stands for a theme that can be picked: its background, surface, border and accent
fn swatch(name: ThemeName) -> [Color; 4] {
    let p = palette(name);
    [p.window, p.surface, p.border, p.accent]
}

/// The [`swatch`] of a theme, whatever the one is that it is drawn with
pub fn dots<'a, Message: 'a>(name: ThemeName) -> Row<'a, Message> {
    let dot = |color: Color| {
        container(space()).width(14).height(14).style(move |theme| {
            // Framed, as some are as dark or light as what is behind them
            container::Style::default().background(color).border(border::rounded(7).width(1).color(colors(theme).text_muted))
        })
    };
    let [window, surface, line, accent] = swatch(name).map(dot);
    row![window, surface, line, accent].spacing(XS)
}

/// A dialog or tooltip, above the rest
pub fn elevated(theme: &Theme) -> container::Style {
    let p = colors(theme);
    container::Style::default().background(p.elevated).border(outline(p.border))
}

/// Where something is still to appear, on a card or dialog. It does not move, so waiting costs no frames.
pub fn skeleton(theme: &Theme) -> container::Style {
    let p = colors(theme);
    let line = border::rounded(RADIUS_SMALL).width(1).color(mix(p.scrollbar, p.card, 0.6));
    container::Style::default().background(p.raised).border(line)
}

/// Where a comic has no cover, on the surface around it
pub fn placeholder(theme: &Theme) -> container::Style {
    let p = colors(theme);
    container::Style::default().border(border::rounded(RADIUS_SMALL).width(1).color(p.border)).color(p.text_muted)
}

pub fn bar(theme: &Theme) -> container::Style {
    container::Style::default().background(colors(theme).surface)
}

/// The bar below the results, with the tint of a selected comic while there are any
pub fn dock(selected: bool) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        let p = colors(theme);
        let style = bar(theme);
        if selected { style.background(mix(p.accent, p.surface, TINT)) } else { style }
    }
}

/// Between a bar and what is beside it
pub fn line<'a, Message: 'a>() -> Container<'a, Message> {
    container(space()).width(Fill).height(1).style(|theme| container::Style::default().background(colors(theme).border))
}

/// Around buttons of which one is active
pub fn group(theme: &Theme) -> container::Style {
    let p = colors(theme);
    container::Style::default().background(p.surface).border(border::rounded(RADIUS + XXS).width(1).color(p.border))
}

/// How many there are of what a label names. In the accent's color while something runs.
pub fn count(running: bool) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        let p = colors(theme);
        let (fill, text) = if running { (p.accent, p.on_accent) } else { (p.raised, p.text) };
        container::Style::default().background(fill).color(text).border(outline(if running { p.accent } else { p.border }))
    }
}

/// How many mistakes there are in what a label names
pub fn mistakes(theme: &Theme) -> container::Style {
    let p = colors(theme);
    container::Style::default().background(p.error_bar).color(p.on_error_bar).border(outline(p.danger))
}

pub fn error_bar(theme: &Theme) -> container::Style {
    let p = colors(theme);
    container::Style::default().background(p.error_bar).color(p.on_error_bar)
}

pub fn success_bar(theme: &Theme) -> container::Style {
    let p = colors(theme);
    container::Style::default().background(p.success_bar).color(p.on_success_bar)
}

/// A small mark next to a label
pub fn dot(theme: &Theme) -> container::Style {
    container::Style::default().background(colors(theme).accent).border(border::rounded(4))
}

/// An overlay that hides all behind it
pub fn page(theme: &Theme) -> container::Style {
    container::Style::default().background(colors(theme).window)
}

/// Over the page behind an overlay
pub fn scrim(theme: &Theme) -> container::Style {
    let a = if theme.mode() == Mode::Light { 0.5 } else { 0.75 };
    container::Style::default().background(Color { a, ..Color::BLACK })
}

fn badge(theme: &Theme, color: Color) -> container::Style {
    let border = border::rounded(RADIUS_SMALL).width(1).color(color);
    container::Style::default().background(colors(theme).window).color(color).border(border)
}

pub fn local_badge(theme: &Theme) -> container::Style {
    badge(theme, colors(theme).local)
}

pub fn komga_badge(theme: &Theme) -> container::Style {
    badge(theme, colors(theme).komga)
}

/// How far a download is, also over a cover. It looks like no button, as it is none.
pub fn status_badge(paused: bool) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        let p = colors(theme);
        badge(theme, if paused { p.text_muted } else { p.accent }).color(p.text)
    }
}

pub fn input(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let p = colors(theme);
    let line = match status {
        text_input::Status::Focused { .. } => p.accent,
        text_input::Status::Hovered => p.text_muted,
        _ => p.border,
    };
    text_input::Style {
        background: p.window.into(),
        border: outline(line),
        icon: p.text_muted,
        placeholder: p.text_muted,
        value: p.text,
        selection: p.selection,
    }
}

/// The closed list. The open one has the shades of [`build`], or those of [`picker_menu`].
pub fn picker(theme: &Theme, status: pick_list::Status) -> pick_list::Style {
    let p = colors(theme);
    let line = match status {
        pick_list::Status::Opened { .. } => p.accent,
        pick_list::Status::Hovered => p.text_muted,
        pick_list::Status::Active => p.border,
    };
    pick_list::Style {
        text_color: p.text,
        placeholder_color: p.text_muted,
        handle_color: p.text_muted,
        background: p.window.into(),
        border: outline(line),
    }
}

/// The open list, in which the line below the mouse looks like that of a [`menu_item`]
pub fn picker_menu(theme: &Theme) -> menu::Style {
    let p = colors(theme);
    menu::Style {
        background: p.elevated.into(),
        border: outline(p.border),
        text_color: p.text,
        selected_text_color: p.text,
        selected_background: p.raised.into(),
        shadow: Shadow::default(),
    }
}

pub fn progress(theme: &Theme) -> progress_bar::Style {
    let p = colors(theme);
    progress_bar::Style { background: p.raised.into(), bar: p.accent.into(), border: border::rounded(RADIUS_SMALL) }
}

pub fn paused_progress(theme: &Theme) -> progress_bar::Style {
    progress_bar::Style { bar: colors(theme).text_muted.into(), ..progress(theme) }
}

/// The bar of a download that is all there, but not in its folder yet
pub fn processing(theme: &Theme) -> progress_bar::Style {
    progress_bar::Style { bar: colors(theme).processing_bar.into(), ..progress(theme) }
}

/// What the color of a status says
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tone {
    Running,
    Processing,
    Waiting,
    Good,
    Bad,
}

fn tone(p: &Palette, tone: Tone) -> Color {
    match tone {
        Tone::Running => p.komga,
        Tone::Processing => p.processing,
        Tone::Waiting => p.warning,
        Tone::Good => p.success,
        Tone::Bad => p.danger,
    }
}

/// The status of a download as a label
pub fn pill(of: Tone) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        let p = colors(theme);
        let color = tone(p, of);
        // Of the color alone, the text would be too faint on its own tint in some themes
        let style = container::Style::default().background(mix(color, p.card, TINT)).color(mix(color, p.text, 0.6));
        style.border(border::rounded(RADIUS_SMALL).width(1).color(mix(color, p.card, 0.5)))
    }
}

/// The box before a step of a download
pub fn step(done: bool) -> impl Fn(&Theme) -> container::Style {
    move |theme| {
        let p = colors(theme);
        let line = border::rounded(RADIUS_SMALL).width(1);
        match done {
            true => container::Style::default().background(p.success).color(p.window).border(line.color(p.success)),
            false => container::Style::default().border(line.color(p.text_muted)),
        }
    }
}

/// A card with a number, which can be pressed
pub fn tile(theme: &Theme, status: button::Status) -> button::Style {
    let p = colors(theme);
    match status {
        button::Status::Hovered | button::Status::Pressed => filled(p.card, p.text, p.text_muted),
        button::Status::Active | button::Status::Disabled => filled(p.card, p.text, p.border),
    }
}

/// A row of the downloads, which lines keep apart. Its ground stays when hovered, or the buttons
/// in it would not be seen.
pub fn download(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let p = colors(theme);
        match status {
            _ if selected => card(true, false)(theme, status),
            button::Status::Hovered | button::Status::Pressed => filled(Color::TRANSPARENT, p.text, p.border),
            button::Status::Active | button::Status::Disabled => filled(Color::TRANSPARENT, p.text, Color::TRANSPARENT),
        }
    }
}

pub fn accent_color(theme: &Theme) -> Color {
    colors(theme).accent
}

pub fn success_color(theme: &Theme) -> Color {
    colors(theme).success
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_follows_the_desktop_and_is_dark_without_a_preference() {
        for (mode, theme) in [(Mode::Dark, ThemeName::Dark), (Mode::Light, ThemeName::Light), (Mode::None, ThemeName::Dark)] {
            assert_eq!(resolve(ThemeName::System, mode), theme);
            // The others are what they are
            assert_eq!(resolve(ThemeName::Nord, mode), ThemeName::Nord);
        }
    }

    #[test]
    fn every_theme_has_its_own_colors() {
        for name in ThemeName::ALL {
            assert!(std::ptr::eq(colors(&theme(name)), palette(name)), "{name}");
            let light = matches!(name, ThemeName::Light | ThemeName::Newsprint);
            assert_eq!(theme(name).mode() == Mode::Light, light, "{name}");
            // Pages are on a dark canvas in all of them
            assert_eq!(canvas(&theme(name)).mode(), Mode::Dark, "{name}");
        }
    }

    #[test]
    fn skeletons_show_in_every_theme() {
        for name in ThemeName::ALL {
            let style = skeleton(&theme(name));
            let Some(iced::Background::Color(fill)) = style.background else { panic!("{name}: no fill") };
            for surface in [palette(name).card, palette(name).elevated] {
                let (fill, line) = (fill.relative_contrast(surface), style.border.color.relative_contrast(surface));
                assert!(fill >= 1.1 && line >= 1.2, "{name}: {fill}, {line}");
                // Fainter than what they stand for
                assert!(fill < palette(name).text_muted.relative_contrast(surface), "{name}: {fill}");
            }
        }
    }

    #[test]
    fn destructive_buttons_are_legible_in_every_theme() {
        use button::Status::{Active, Hovered, Pressed};
        for name in ThemeName::ALL {
            for status in [Active, Hovered, Pressed] {
                let style = destructive(&theme(name), status);
                let Some(iced::Background::Color(fill)) = style.background else { panic!("{name}: no fill") };
                let contrast = style.text_color.relative_contrast(fill);
                assert!(contrast >= 4.5, "{name}: {status:?} has {contrast}");
            }
        }
    }

    #[test]
    fn the_danger_zone_is_seen_and_legible_in_every_theme() {
        for name in ThemeName::ALL {
            let (style, p) = (danger_zone(&theme(name)), palette(name));
            let Some(iced::Background::Color(fill)) = style.background else { panic!("{name}: no fill") };
            assert_ne!(fill, p.card, "{name}");
            for (what, color, least) in
                [("text", p.text, 4.5), ("the question", p.danger, 3.0), ("its frame", style.border.color, 1.4)]
            {
                let contrast = color.relative_contrast(fill);
                assert!(contrast >= least, "{name}: {what} has {contrast}");
            }
        }
    }

    #[test]
    fn every_theme_has_its_own_swatch() {
        let all: Vec<_> = ThemeName::ALL.into_iter().filter(|name| *name != ThemeName::System).map(swatch).collect();
        assert!(all.iter().enumerate().all(|(i, one)| !all[..i].contains(one)));
    }

    #[test]
    fn menus_are_legible_in_every_theme() {
        use button::Status::{Active, Disabled, Hovered, Pressed};
        for name in ThemeName::ALL {
            let theme = theme(name);
            let of = |status| {
                let style = menu_item(&theme, status);
                let Some(iced::Background::Color(fill)) = style.background else { panic!("{name}: no fill") };
                (fill, style.text_color)
            };
            for status in [Active, Hovered, Pressed, Disabled] {
                let (fill, text) = of(status);
                let contrast = text.relative_contrast(fill);
                assert!(contrast >= 4.5, "{name}: {status:?} has {contrast}");
            }
            assert_ne!(of(Active).1, of(Disabled).1, "{name}");
            assert_ne!(of(Active).0, of(Hovered).0, "{name}");
            assert_eq!(elevated(&theme).background, Some(of(Active).0.into()), "{name}");
        }
    }

    #[test]
    fn the_order_of_the_results_is_legible_in_every_theme() {
        use pick_list::Status::{Active, Hovered, Opened};
        for name in ThemeName::ALL {
            let theme = theme(name);
            let check = |what: &str, text: Color, background: iced::Background| {
                let iced::Background::Color(fill) = background else { panic!("{name}: no fill") };
                let contrast = text.relative_contrast(fill);
                assert!(contrast >= 4.5, "{name}: {what} has {contrast}");
            };
            for status in [Active, Hovered, Opened { is_hovered: false }, Opened { is_hovered: true }] {
                let style = picker(&theme, status);
                check("the closed list", style.text_color, style.background);
                check("its arrow", style.handle_color, style.background);
            }
            let open = picker_menu(&theme);
            check("the open list", open.text_color, open.background);
            check("its line below the mouse", open.selected_text_color, open.selected_background);
            assert_ne!(open.background, open.selected_background, "{name}");
            check("its label", muted(&theme).color.unwrap(), palette(name).window.into());
            for (open, status) in
                [(false, button::Status::Active), (true, button::Status::Active), (true, button::Status::Hovered)]
            {
                let style = toggle(open, true)(&theme, status);
                check("the button of the filters", style.text_color, style.background.unwrap());
            }
        }
    }

    #[test]
    fn the_selection_box_is_seen_and_seen_through_in_every_theme() {
        for name in ThemeName::ALL {
            let (fill, border) = marquee(&theme(name));
            assert!(fill.a > 0.0 && fill.a < 0.5 && border.color.a == 1.0, "{name}");
            let contrast = border.color.relative_contrast(palette(name).window);
            assert!(contrast >= 3.0, "{name}: {contrast}");
        }
    }

    #[test]
    fn selected_comics_stand_out_and_are_legible_in_every_theme() {
        use button::Status::{Active, Hovered, Pressed};
        for name in ThemeName::ALL {
            let (theme, p) = (theme(name), palette(name));
            for status in [Active, Hovered, Pressed] {
                let style = card(true, false)(&theme, status);
                let Some(iced::Background::Color(fill)) = style.background else { panic!("{name}: no fill") };
                // The facts too, as muted text would be too faint on the tint
                assert_eq!(on_card(true)(&theme).color, None);
                let contrast = style.text_color.relative_contrast(fill);
                assert!(contrast >= 4.5, "{name}: {status:?} has {contrast}");
                let (line, tint) = (style.border.color.relative_contrast(fill), fill.relative_contrast(p.card));
                assert!(line >= 3.0 && tint >= 1.05, "{name}: {status:?} has {line}, {tint}");
                assert_ne!(style.border.color, card(false, false)(&theme, status).border.color, "{name}: {status:?}");
                // The open one stands out whether it is selected or not
                for selected in [false, true] {
                    let (open, other) = (card(selected, true)(&theme, status), card(selected, false)(&theme, status));
                    let Some(iced::Background::Color(fill)) = open.background else { panic!("{name}: no fill") };
                    assert!(open.border.width > other.border.width, "{name}: {status:?}");
                    let line = open.border.color.relative_contrast(fill);
                    assert!(line >= 2.0, "{name}: {status:?} has {line}");
                }
            }
            // The bar with what to do with them too
            let Some(iced::Background::Color(fill)) = dock(true)(&theme).background else { panic!("{name}: no fill") };
            assert!(p.text.relative_contrast(fill) >= 4.5, "{name}");
            assert_ne!(dock(true)(&theme).background, dock(false)(&theme).background, "{name}");
            for paused in [false, true] {
                let style = status_badge(paused)(&theme);
                let Some(iced::Background::Color(fill)) = style.background else { panic!("{name}: no fill") };
                let contrast = style.text_color.unwrap().relative_contrast(fill);
                assert!(contrast >= 4.5, "{name}: the status has {contrast}");
            }
        }
    }

    #[test]
    fn the_status_of_a_download_is_legible_in_every_theme() {
        for name in ThemeName::ALL {
            for of in [Tone::Running, Tone::Processing, Tone::Waiting, Tone::Good, Tone::Bad] {
                let style = pill(of)(&theme(name));
                let Some(iced::Background::Color(fill)) = style.background else { panic!("{name}: no fill") };
                let contrast = style.text_color.unwrap().relative_contrast(fill);
                assert!(contrast >= 4.5, "{name}: {of:?} has {contrast}");
            }
        }
    }

    #[test]
    fn texts_are_legible_in_every_theme() {
        for name in ThemeName::ALL {
            let p = palette(name);
            let check = |what: &str, text: Color, background: Color, least: f32| {
                let contrast = text.relative_contrast(background);
                assert!(contrast >= least, "{name}: {what} has {contrast}, not {least}");
            };
            for background in [p.window, p.surface, p.card, p.elevated] {
                check("text", p.text, background, 7.0);
                check("secondary", p.text_secondary, background, 4.5);
                check("muted", p.text_muted, background, 4.5);
                for color in [p.accent, p.success, p.warning, p.danger, p.local, p.komga] {
                    check("a color", color, background, 4.0);
                }
                check("a scrollbar", p.scrollbar, background, 1.9);
            }
            check("text on raised", p.text, p.raised, 7.0);
            check("muted on raised", p.text_muted, p.raised, 3.3);
            check("a disabled button", p.on_disabled, p.disabled, 3.5);
            check("an accent button", p.on_accent, p.accent, 4.4);
            check("a hovered accent button", p.on_accent, p.accent_hover, 4.4);
            check("the error bar", p.on_error_bar, p.error_bar, 4.5);
            check("the success bar", p.on_success_bar, p.success_bar, 4.5);
        }
    }
}
