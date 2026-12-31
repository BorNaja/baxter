//! The window that opens in place of the app while another baxter has the data directory.

use super::theme;
use crate::config::ThemeName;
use anyhow::{Context, Result};
use iced::keyboard::{self, Key, key::Named};
use iced::widget::{button, column, container, text};
use iced::{Center, Element, Fill, Size, Task};

#[derive(Debug, Clone, PartialEq)]
struct Close;

/// Say so, and return once the window is closed
pub fn run() -> Result<()> {
    // Windows shows this nowhere, nor does a desktop menu
    super::report("baxter is already running");
    let size = Size::new(420.0, 190.0);
    iced::application(|| (), |(): &mut (), Close| -> Task<Close> { iced::exit() }, view)
        .title("baxter")
        .theme(|(): &()| theme::theme(ThemeName::Dark))
        .subscription(|(): &()| keyboard::listen().filter_map(on_key))
        .window(iced::window::Settings { size, resizable: false, ..super::window_settings() })
        .run()
        .context("Cannot open the window")
}

fn on_key(event: keyboard::Event) -> Option<Close> {
    match event {
        // Not the Enter that started it, if that is still held
        keyboard::Event::KeyPressed { key: Key::Named(Named::Enter | Named::Escape), repeat: false, .. } => Some(Close),
        _ => None,
    }
}

fn view((): &()) -> Element<'_, Close> {
    let close = button(text("Close").size(theme::BODY)).padding(theme::LARGE).style(theme::primary).on_press(Close);
    let note = text("Go on in its window. Two at once would get in each other's way.").size(theme::LABEL).style(theme::muted);
    let content = column![text("baxter is already running").size(theme::HEADING), note.center(), close];
    container(content.spacing(theme::L).align_x(Center)).center(Fill).padding(theme::XL).style(theme::page).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::keyboard::{Location, Modifiers, key};

    #[test]
    fn enter_and_escape_close_it() {
        let press = |name, repeat| {
            on_key(keyboard::Event::KeyPressed {
                key: Key::Named(name),
                modified_key: Key::Named(name),
                physical_key: key::Physical::Unidentified(key::NativeCode::Unidentified),
                location: Location::Standard,
                modifiers: Modifiers::empty(),
                text: None,
                repeat,
            })
        };
        assert_eq!((press(Named::Enter, false), press(Named::Escape, false)), (Some(Close), Some(Close)));
        assert_eq!((press(Named::Enter, true), press(Named::Tab, false)), (None, None));
    }
}
