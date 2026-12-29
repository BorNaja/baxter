//! The menu that a right click on the results opens.

use super::state::{Action, App, Message};
use super::theme;
use crate::process;
use crate::scraper::ComicResult;
use iced::advanced::widget::{Operation, Tree};
use iced::advanced::{Clipboard, Layout, Renderer, Shell, Widget, layout, mouse, renderer};
use iced::keyboard::{self, Key, key::Named};
use iced::widget::{button, column, container, text};
use iced::{Element, Event, Fill, Length, Point, Rectangle, Size, Task, Theme, clipboard, touch};
use std::time::Duration;

/// How long it is said that a link was copied
const COPIED: Duration = Duration::from_secs(2);
const WIDTH: f32 = 190.0;
/// The least space between the menu and the edges of the window
const MARGIN: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Menu {
    /// Where the click was, in the window
    pub at: Point,
    /// The index of the comic that was clicked, unless that was between them
    pub on: Option<usize>,
}

impl App {
    /// Like in a file manager: a comic that is not selected becomes the only one that is
    pub fn open_menu(&mut self, at: Point, on: Option<usize>) {
        let browse = &mut self.browse;
        if let Some(index) = on {
            browse.selection.point(&browse.comics, index);
        }
        browse.menu = Some(Menu { at, on });
    }

    fn comic(&self, index: usize) -> Option<&ComicResult> {
        self.browse.comics.get(index)
    }

    pub fn pause_comic(&mut self, index: usize) {
        if let Some(url) = self.comic(index).map(|c| c.page_url.clone()) {
            self.pause(|t| t.url == url);
        }
    }

    pub fn resume_comic(&mut self, index: usize) -> Task<Message> {
        let Some(url) = self.comic(index).map(|c| c.page_url.clone()) else { return Task::none() };
        self.resume(|t| t.url == url)
    }

    pub fn open_comic_page(&self, index: usize) -> Task<Message> {
        let Some(url) = self.comic(index).map(|c| c.page_url.clone()) else { return Task::none() };
        Task::future(async move { Message::Opened(process::open_page(&url).await) })
    }

    pub fn show_comic_folder(&self, index: usize) -> Task<Message> {
        let folder = self.comic(index).and_then(|c| self.finished_folder(&c.page_url));
        let Some(folder) = folder.map(Into::into) else { return Task::none() };
        Task::future(async move { Message::Opened(process::open_folder(folder).await) })
    }

    pub fn copy_link(&mut self, index: usize) -> Task<Message> {
        let Some(url) = self.comic(index).map(|c| c.page_url.clone()) else { return Task::none() };
        let id = self.next_id();
        self.browse.copied = Some(id);
        let over = Task::future(async move {
            tokio::time::sleep(COPIED).await;
            Message::CopiedNoteOver(id)
        });
        Task::batch([clipboard::write(url), over])
    }

    /// What the menu has, and what each does, unless it cannot now
    pub(super) fn menu_items(&self, menu: Menu) -> Vec<(String, Option<Action>)> {
        let selected = self.browse.selection.len();
        let Some(index) = menu.on else {
            let any = !self.browse.drawn().0.is_empty();
            let mut items = vec![("Select all".to_string(), any.then_some(Action::SelectAll))];
            if selected > 0 {
                items.push(("Clear selection".into(), Some(Action::ClearSelection)));
            }
            // As F5 does
            items.push(("Refresh".into(), Some(Action::ApplyFilters)));
            return items;
        };
        let queueable = self.queueable().count();
        let download = (queueable > 0).then_some(Action::QueueSelected);
        if selected > 1 {
            return vec![(format!("Download ({queueable})"), download), ("Clear selection".into(), Some(Action::ClearSelection))];
        }
        let Some(comic) = self.comic(index) else { return Vec::new() };
        let mut items = vec![
            ("Download".to_string(), download),
            ("Details".into(), Some(Action::Open(index))),
            ("Open page".into(), Some(Action::OpenComicPage(index))),
            ("Copy link".into(), Some(Action::CopyLink(index))),
        ];
        if self.finished_folder(&comic.page_url).is_some() {
            items.push(("Show folder".into(), Some(Action::ShowComicFolder(index))));
        }
        if self.unfinished_of(&comic.page_url).any(|t| t.can_pause()) {
            items.push(("Pause".into(), Some(Action::PauseComic(index))));
        }
        if self.unfinished_of(&comic.page_url).any(|t| t.is_paused()) {
            // Not before it has stopped
            let resume = self.unfinished_of(&comic.page_url).any(|t| self.can_resume(t));
            items.push(("Resume".into(), resume.then_some(Action::ResumeComic(index))));
        }
        items
    }
}

/// The menu, if it is open, as a layer over the window
pub fn view(app: &App) -> Option<Element<'_, Action>> {
    let menu = app.browse.menu?;
    let items = app.menu_items(menu).into_iter().map(|(label, action)| {
        button(text(label).size(13)).padding([6, 12]).width(Fill).style(theme::menu_item).on_press_maybe(action).into()
    });
    let content = container(column(items)).padding(4).width(WIDTH).style(theme::elevated).into();
    Some(Element::new(Popup { content, at: menu.at }))
}

/// Shows its content at a point of the window, and closes the menu on what happens elsewhere.
/// That still gets to where it happens: a click beside the menu is a click like any other.
struct Popup<'a, R = iced::Renderer> {
    content: Element<'a, Action, Theme, R>,
    at: Point,
}

/// Where something of this size goes, to be at `at` but whole in the window
fn place(at: Point, size: Size, window: Size) -> Point {
    let fit = |at: f32, size: f32, window: f32| at.min(window - size - MARGIN).max(MARGIN);
    Point::new(fit(at.x, size.width, window.width), fit(at.y, size.height, window.height))
}

impl<R: Renderer> Widget<Action, Theme, R> for Popup<'_, R> {
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        Size::new(Fill, Fill)
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &R, limits: &layout::Limits) -> layout::Node {
        let window = limits.max();
        let limits = layout::Limits::new(Size::ZERO, window);
        let content = self.content.as_widget_mut().layout(&mut tree.children[0], renderer, &limits);
        let at = place(self.at, content.size(), window);
        layout::Node::with_children(window, vec![content.move_to(at)])
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &R, operation: &mut dyn Operation) {
        for layout in layout.children() {
            self.content.as_widget_mut().operate(&mut tree.children[0], layout, renderer, operation);
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &R,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Action>,
        viewport: &Rectangle,
    ) {
        let Some(layout) = layout.children().next() else { return };
        let content = self.content.as_widget_mut();
        content.update(&mut tree.children[0], event, layout, cursor, renderer, clipboard, shell, viewport);
        match event {
            // Here and not as a shortcut, as a text input that has the focus would take it
            Event::Keyboard(keyboard::Event::KeyPressed { key: Key::Named(Named::Escape), .. }) => {
                shell.publish(Action::CloseMenu);
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::ButtonPressed(_)) | Event::Touch(touch::Event::FingerPressed { .. }) => {
                // Under a dialog, it is not for here
                if cursor.is_over(layout.bounds()) {
                    shell.capture_event();
                } else if !cursor.is_levitating() {
                    shell.publish(Action::CloseMenu);
                }
            }
            Event::Mouse(mouse::Event::WheelScrolled { .. }) => shell.publish(Action::CloseMenu),
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &R,
    ) -> mouse::Interaction {
        let Some(layout) = layout.children().next() else { return mouse::Interaction::None };
        let content = self.content.as_widget();
        match content.mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer) {
            // What is below does not light up
            mouse::Interaction::None if cursor.is_over(layout.bounds()) => mouse::Interaction::Idle,
            interaction => interaction,
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut R,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        for layout in layout.children() {
            self.content.as_widget().draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_menu_is_whole_in_the_window() {
        for window in [Size::new(640.0, 480.0), Size::new(1200.0, 820.0)] {
            let size = Size::new(WIDTH, 200.0);
            let (right, bottom) = (window.width - WIDTH - MARGIN, window.height - 200.0 - MARGIN);
            for (at, expected) in [
                ((50.0, 60.0), (50.0, 60.0)),
                ((window.width - 1.0, 60.0), (right, 60.0)),
                ((50.0, window.height - 1.0), (50.0, bottom)),
                ((window.width - 1.0, window.height - 1.0), (right, bottom)),
                ((0.0, 0.0), (MARGIN, MARGIN)),
            ] {
                assert_eq!(place(at.into(), size, window), expected.into(), "{at:?} in {window:?}");
            }
        }
    }

    // The renderer `()` is only in debug builds of iced
    #[cfg(debug_assertions)]
    #[test]
    fn what_happens_beside_a_menu_closes_it_and_goes_on() {
        use iced::widget::space;
        use mouse::Button::{Left, Right};
        let on = |event: Event, x: f32, y: f32| {
            let content = button(space()).width(100).height(50).on_press(Action::SelectAll).into();
            let mut popup: Popup<'_, ()> = Popup { content, at: Point::new(620.0, 470.0) };
            let mut tree = Tree::empty();
            popup.diff(&mut tree);
            let window = Size::new(640.0, 480.0);
            let node = popup.layout(&mut tree, &(), &layout::Limits::new(Size::ZERO, window));
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            let (layout, cursor) = (Layout::new(&node), mouse::Cursor::Available(Point::new(x, y)));
            let clipboard = &mut iced::advanced::clipboard::Null;
            popup.update(&mut tree, &event, layout, cursor, &(), clipboard, &mut shell, &Rectangle::with_size(window));
            let captured = shell.is_event_captured();
            (matches!(messages[..], [Action::CloseMenu]), captured)
        };
        for button in [Left, Right] {
            let press = Event::Mouse(mouse::Event::ButtonPressed(button));
            assert_eq!(on(press.clone(), 100.0, 100.0), (true, false), "{button:?}");
            // It was moved to here
            assert_eq!(on(press, 540.0, 430.0), (false, true), "{button:?}");
        }
        let delta = mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 };
        assert_eq!(on(Event::Mouse(mouse::Event::WheelScrolled { delta }), 100.0, 100.0), (true, false));
    }
}
