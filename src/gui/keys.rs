//! The shortcuts that work everywhere in the window.

use super::state::{Action, App, Message, View};
use super::{browse, focus, settings::Edit};
use iced::advanced::{Clipboard, Layout, Renderer, Shell, Widget, layout, mouse, renderer, widget::Tree};
use iced::keyboard::{self, Key, Modifiers, key::Code, key::Named, key::Physical};
use iced::widget::operation;
use iced::{Element, Event, Length, Rectangle, Size, Task, event, window};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shortcut {
    Quit,
    Show(View),
    FindComics,
    Refresh,
    SaveSettings,
    NextInput,
    PreviousInput,
    SelectAll,
    /// Open the selected comic
    OpenSelected,
    /// Pause or resume the selected download
    TogglePause,
    /// Close what is on top, or else select nothing
    Dismiss,
}

pub fn shortcut(key: &Key, physical: Physical, modifiers: Modifiers) -> Option<Shortcut> {
    if modifiers.command() && !modifiers.alt() {
        return Some(match key.to_latin(physical)?.to_ascii_lowercase() {
            'q' => Shortcut::Quit,
            '1' => Shortcut::Show(View::Browse),
            '2' => Shortcut::Show(View::Downloads),
            '3' | ',' => Shortcut::Show(View::Settings),
            'l' => Shortcut::FindComics,
            'r' => Shortcut::Refresh,
            's' => Shortcut::SaveSettings,
            // Where digits need Shift, as on AZERTY, their keys count
            _ => match physical {
                Physical::Code(Code::Digit1) => Shortcut::Show(View::Browse),
                Physical::Code(Code::Digit2) => Shortcut::Show(View::Downloads),
                Physical::Code(Code::Digit3) => Shortcut::Show(View::Settings),
                _ => return None,
            },
        });
    }
    match key {
        Key::Named(Named::F4) if modifiers.alt() => Some(Shortcut::Quit),
        Key::Named(Named::F5) => Some(Shortcut::Refresh),
        // It switches windows
        Key::Named(Named::Tab) if modifiers.alt() => None,
        Key::Named(Named::Tab) if modifiers.shift() => Some(Shortcut::PreviousInput),
        Key::Named(Named::Tab) => Some(Shortcut::NextInput),
        Key::Named(Named::Escape) => Some(Shortcut::Dismiss),
        _ => None,
    }
}

/// Those that a text input with the focus takes for itself, so the [`Shield`] must not know them
fn when_not_typing(key: &Key, physical: Physical, modifiers: Modifiers) -> Option<Shortcut> {
    match key {
        Key::Named(Named::Enter) if modifiers.is_empty() => Some(Shortcut::OpenSelected),
        Key::Named(Named::Space) if modifiers.is_empty() => Some(Shortcut::TogglePause),
        _ if modifiers == Modifiers::COMMAND && key.to_latin(physical)?.eq_ignore_ascii_case(&'a') => Some(Shortcut::SelectAll),
        _ => None,
    }
}

/// For `event::listen_with`
pub fn on_event(event: Event, status: event::Status, id: window::Id) -> Option<Message> {
    if let Event::Window(window::Event::Opened { .. } | window::Event::Rescaled(_)) = event {
        return Some(Message::Rescaled(id));
    }
    if let Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = event {
        // On X11 they come with every turn of the wheel, and each message builds the whole view anew
        static HELD: AtomicU32 = AtomicU32::new(0);
        let changed = HELD.swap(modifiers.bits(), Relaxed) != modifiers.bits();
        return changed.then_some(Message::Modifiers(modifiers));
    }
    let Event::Keyboard(keyboard::Event::KeyPressed { key, physical_key, modifiers, repeat, .. }) = event else { return None };
    // The shield captures those with Ctrl. Escape in a text input only leaves the input.
    if status == event::Status::Captured && !modifiers.command() {
        return None;
    }
    // Holding Tab moves on, but holding Ctrl+R must not fetch again and again
    let typed = status == event::Status::Captured;
    let shortcut = shortcut(&key, physical_key, modifiers)
        .or_else(|| if typed { None } else { when_not_typing(&key, physical_key, modifiers) })?;
    let moves = matches!(shortcut, Shortcut::NextInput | Shortcut::PreviousInput);
    (!repeat || moves).then_some(Message::Shortcut(shortcut))
}

/// An empty layer above all others, which keeps the shortcuts from the text inputs: they
/// would type the "1" of Ctrl+1
pub struct Shield;

impl<Message, Theme, R: Renderer> Widget<Message, Theme, R> for Shield {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Shrink, Length::Shrink)
    }

    fn layout(&mut self, _: &mut Tree, _: &R, _: &layout::Limits) -> layout::Node {
        layout::Node::new(Size::ZERO)
    }

    fn draw(&self, _: &Tree, _: &mut R, _: &Theme, _: &renderer::Style, _: Layout<'_>, _: mouse::Cursor, _: &Rectangle) {}

    fn update(
        &mut self,
        _: &mut Tree,
        event: &Event,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &R,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        if let Event::Keyboard(keyboard::Event::KeyPressed { key, physical_key, modifiers, .. }) = event
            && modifiers.command()
            && shortcut(key, *physical_key, *modifiers).is_some()
        {
            shell.capture_event();
        }
    }
}

impl<'a, Message: 'a, Theme: 'a, R: Renderer + 'a> From<Shield> for Element<'a, Message, Theme, R> {
    fn from(shield: Shield) -> Self {
        Element::new(shield)
    }
}

impl App {
    pub fn shortcut(&mut self, shortcut: Shortcut) -> Task<Message> {
        if self.quitting.is_some() {
            return if shortcut == Shortcut::Dismiss { self.act(Action::KeepOpen) } else { Task::none() };
        }
        let covered = self.dialog().is_some() || self.peek.is_some();
        let action = match shortcut {
            Shortcut::Quit => return self.request_quit(),
            Shortcut::Show(view) => Action::Show(view),
            Shortcut::FindComics => {
                return Task::batch([self.act(Action::Show(View::Browse)), operation::focus(browse::SEARCH)]);
            }
            Shortcut::Dismiss if self.peek.is_some() => Action::ClosePeek,
            Shortcut::Dismiss if self.detail.is_some() => Action::CloseDetail,
            Shortcut::Dismiss if self.storage.asking.is_some() => Action::Settings(Edit::KeepAll),
            // The rest is for the view, not for what is under an overlay
            _ if covered => return Task::none(),
            Shortcut::NextInput => return operation::focus_next().chain(focus::reveal()),
            Shortcut::PreviousInput => return operation::focus_previous().chain(focus::reveal()),
            Shortcut::Refresh if self.view == View::Browse => Action::ApplyFilters,
            Shortcut::SelectAll if self.view == View::Browse => Action::SelectAll,
            Shortcut::OpenSelected if self.view == View::Browse => match self.browse.only_selected() {
                Some(index) => Action::Open(index),
                None => return Task::none(),
            },
            Shortcut::Dismiss if self.view == View::Browse => Action::ClearSelection,
            Shortcut::Dismiss if self.view == View::Downloads => Action::SelectDownload(None),
            Shortcut::TogglePause if self.view == View::Downloads => match self.dashboard.selected {
                Some(id) => Action::TogglePause(id),
                None => return Task::none(),
            },
            Shortcut::SaveSettings if self.view == View::Settings && self.settings.can_save() => Action::Settings(Edit::Save),
            Shortcut::Refresh
            | Shortcut::SaveSettings
            | Shortcut::SelectAll
            | Shortcut::OpenSelected
            | Shortcut::TogglePause
            | Shortcut::Dismiss => {
                return Task::none();
            }
        };
        // A key is no second click, nor the first of two
        self.browse.opened = None;
        let task = self.act(action);
        self.browse.uncovered = None;
        task
    }
}

// The renderer `()` is only in debug builds of iced
#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use iced::advanced::clipboard;
    use iced::keyboard::Location;

    fn press(modifiers: Modifiers, key: &str, code: Code) -> Event {
        let key = Key::Character(key.into());
        Event::Keyboard(keyboard::Event::KeyPressed {
            modified_key: key.clone(),
            key,
            physical_key: Physical::Code(code),
            location: Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    }

    /// Whether the text inputs below do not get it
    fn shielded(event: &Event) -> bool {
        let (node, mut messages) = (layout::Node::new(Size::ZERO), Vec::<()>::new());
        let mut shell = Shell::new(&mut messages);
        Widget::<(), (), ()>::update(
            &mut Shield,
            &mut Tree::empty(),
            event,
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &(),
            &mut clipboard::Null,
            &mut shell,
            &Rectangle::default(),
        );
        shell.is_event_captured()
    }

    #[test]
    fn text_inputs_get_only_what_is_no_shortcut() {
        for (key, code) in [
            ("1", Code::Digit1),
            ("2", Code::Digit2),
            ("3", Code::Digit3),
            (",", Code::Comma),
            ("q", Code::KeyQ),
            ("l", Code::KeyL),
            ("r", Code::KeyR),
            ("s", Code::KeyS),
            // AZERTY
            ("&", Code::Digit1),
            ("é", Code::Digit2),
            ("\"", Code::Digit3),
        ] {
            assert!(shielded(&press(Modifiers::COMMAND, key, code)), "{key}");
            assert!(!shielded(&press(Modifiers::empty(), key, code)), "{key}");
        }
        for (key, code) in [("a", Code::KeyA), ("c", Code::KeyC), ("v", Code::KeyV), ("x", Code::KeyX)] {
            assert!(!shielded(&press(Modifiers::COMMAND, key, code)), "{key}");
        }
    }

    #[test]
    fn digits_count_by_character_then_by_key() {
        let read = |key: &str, code| shortcut(&Key::Character(key.into()), Physical::Code(code), Modifiers::COMMAND);
        for (key, code, view) in [
            ("&", Code::Digit1, View::Browse),
            ("é", Code::Digit2, View::Downloads),
            ("\"", Code::Digit3, View::Settings),
            ("1", Code::Numpad1, View::Browse),
            // What the key types goes first
            ("3", Code::Digit1, View::Settings),
        ] {
            assert_eq!(read(key, code), Some(Shortcut::Show(view)), "{key}");
        }
        assert_eq!(read("'", Code::Digit4), None);
    }
}
