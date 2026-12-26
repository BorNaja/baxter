//! The shortcuts that work everywhere in the window.

use super::state::{Action, App, Message, View};
use super::{browse, settings::Edit};
use iced::advanced::{Clipboard, Layout, Renderer, Shell, Widget, layout, mouse, renderer, widget::Tree};
use iced::keyboard::{self, Key, Modifiers, key::Named, key::Physical};
use iced::widget::operation;
use iced::{Element, Event, Length, Rectangle, Size, Task, event, window};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shortcut {
    Quit,
    Show(View),
    FindComics,
    Refresh,
    SaveSettings,
    NextInput,
    PreviousInput,
    /// Close what is on top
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
            _ => return None,
        });
    }
    match key {
        Key::Named(Named::F4) if modifiers.alt() => Some(Shortcut::Quit),
        Key::Named(Named::F5) => Some(Shortcut::Refresh),
        Key::Named(Named::Tab) if modifiers.shift() => Some(Shortcut::PreviousInput),
        Key::Named(Named::Tab) => Some(Shortcut::NextInput),
        Key::Named(Named::Escape) => Some(Shortcut::Dismiss),
        _ => None,
    }
}

/// For `event::listen_with`
pub fn on_event(event: Event, status: event::Status, _: window::Id) -> Option<Message> {
    let Event::Keyboard(keyboard::Event::KeyPressed { key, physical_key, modifiers, repeat, .. }) = event else { return None };
    // The shield captures those with Ctrl. Escape in a text input only leaves the input.
    if status == event::Status::Captured && !modifiers.command() {
        return None;
    }
    // Holding Tab moves on, but holding Ctrl+R must not fetch again and again
    let shortcut = shortcut(&key, physical_key, modifiers)?;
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
        let covered = self.detail.is_some() || self.peek.is_some();
        let action = match shortcut {
            Shortcut::Quit => return self.request_quit(),
            Shortcut::Show(view) => Action::Show(view),
            Shortcut::FindComics => {
                return Task::batch([self.act(Action::Show(View::Browse)), operation::focus(browse::SEARCH)]);
            }
            Shortcut::Dismiss if self.peek.is_some() => Action::ClosePeek,
            Shortcut::Dismiss if self.detail.is_some() => Action::CloseDetail,
            Shortcut::Dismiss if self.settings.asking => Action::Settings(Edit::KeepAll),
            // The rest is for the view, not for what is under an overlay
            _ if covered => return Task::none(),
            Shortcut::NextInput => return operation::focus_next(),
            Shortcut::PreviousInput => return operation::focus_previous(),
            Shortcut::Refresh if self.view == View::Browse => Action::ApplyFilters,
            Shortcut::SaveSettings if self.view == View::Settings && self.settings.can_save() => Action::Settings(Edit::Save),
            Shortcut::Refresh | Shortcut::SaveSettings | Shortcut::Dismiss => return Task::none(),
        };
        self.act(action)
    }
}
