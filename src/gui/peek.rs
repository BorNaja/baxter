//! The overlay that shows the pages of a finished download, on top of `crate::peek`.

use super::state::{Action, App, Message};
use super::theme;
use crate::cbz::PageInfo;
use crate::download;
use crate::peek::{self, Peek};
use anyhow::Result;
use iced::keyboard::{Key, key::Named};
use iced::widget::{
    button, center, column, container, image, operation, pick_list, responsive, row, scrollable, space, text, themer,
};
use iced::{Center, ContentFit, Element, Fill, Size, Task, Theme};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use tokio::task::spawn_blocking;

const PAGE: &str = "page";
const ZOOM_STEP: f32 = 1.25;
/// Of the size that fits
const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Turn {
    Previous,
    Next,
    First,
    Last,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fit {
    Window,
    Width,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Zoom {
    In,
    Out,
    Reset,
}

pub enum Book {
    Opening,
    Open(Peek),
    Failed(String),
}

/// A decoded page
pub struct Page {
    /// None if not even the header can be read
    pub info: Option<PageInfo>,
    /// Or why it does not decode
    pub image: Result<image::Handle, String>,
}

impl Page {
    pub async fn decode(book: &Peek, index: usize) -> Self {
        let shown = book.page(index).await;
        let image = shown.image.ok_or_else(|| shown.error.unwrap_or_default()).map(|image| {
            let pixels = image.into_rgba8();
            image::Handle::from_rgba(pixels.width(), pixels.height(), pixels.into_raw())
        });
        Self { info: shown.info, image }
    }
}

pub struct Viewer {
    title: String,
    /// Empty until it is known which are there
    pub files: Vec<PathBuf>,
    file: usize,
    /// Only answers to this request count
    id: u64,
    pub book: Book,
    pub index: usize,
    /// The page shown and the ones next to it, as far as they are decoded
    pub pages: BTreeMap<usize, Page>,
    /// One at a time, so that leafing fast does not queue up pages nobody sees
    pub decoding: Option<usize>,
    fit: Fit,
    zoom: f32,
}

/// A file in the switcher
#[derive(Debug, Clone, PartialEq)]
struct File {
    index: usize,
    name: String,
}

impl fmt::Display for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}. {}", self.index + 1, self.name)
    }
}

impl Viewer {
    fn count(&self) -> usize {
        if let Book::Open(book) = &self.book { book.pages.len() } else { 0 }
    }

    /// Whether another page is shown now
    fn turn(&mut self, turn: Turn) -> bool {
        let last = self.count().saturating_sub(1);
        let index = match turn {
            Turn::Previous => self.index.saturating_sub(1),
            Turn::Next => (self.index + 1).min(last),
            Turn::First => 0,
            Turn::Last => last,
        };
        let turned = index != self.index;
        self.index = index;
        self.pages.retain(|&page, _| page.abs_diff(index) <= 1);
        turned
    }

    fn zoom(&mut self, zoom: Zoom) {
        self.zoom = match zoom {
            Zoom::In => (self.zoom * ZOOM_STEP).min(MAX_ZOOM),
            Zoom::Out => (self.zoom / ZOOM_STEP).max(MIN_ZOOM),
            Zoom::Reset => 1.0,
        };
    }

    /// The page to decode next: the one shown, or else one next to it
    fn wanted(&self) -> Option<usize> {
        let around = [Some(self.index), Some(self.index + 1), self.index.checked_sub(1)];
        around.into_iter().flatten().find(|page| *page < self.count() && !self.pages.contains_key(page))
    }

    fn decode(&mut self) -> Task<Message> {
        if self.decoding.is_some() {
            return Task::none();
        }
        let (Some(index), Book::Open(book)) = (self.wanted(), &self.book) else { return Task::none() };
        let (id, book) = (self.id, book.clone());
        self.decoding = Some(index);
        Task::future(async move { Message::PeekPage { id, index, page: Page::decode(&book, index).await } })
    }
}

/// How large an image is shown in `area`
fn scaled(image: Size, area: Size, fit: Fit, zoom: f32) -> Size {
    let width = area.width / image.width.max(1.0);
    let scale = match fit {
        Fit::Window => width.min(area.height / image.height.max(1.0)),
        Fit::Width => width,
    };
    image * (scale * zoom)
}

/// What a key does while the viewer is open, besides the shortcuts
pub fn on_key(key: &Key) -> Option<Action> {
    Some(match key.as_ref() {
        Key::Named(Named::ArrowLeft) | Key::Character("k") => Action::Turn(Turn::Previous),
        Key::Named(Named::ArrowRight | Named::Space) | Key::Character("j" | " ") => Action::Turn(Turn::Next),
        Key::Named(Named::Home) => Action::Turn(Turn::First),
        Key::Named(Named::End) => Action::Turn(Turn::Last),
        // "=" is "+" without Shift on many keyboards
        Key::Character("+" | "=") => Action::Zoom(Zoom::In),
        Key::Character("-") => Action::Zoom(Zoom::Out),
        Key::Character("0") => Action::Zoom(Zoom::Reset),
        _ => return None,
    })
}

impl App {
    pub fn open_peek(&mut self, id: u64) -> Task<Message> {
        let request = self.next_id();
        let Some(task) = self.downloads.iter().find(|t| t.id == id) else { return Task::none() };
        match peek::files(task) {
            Ok(files) => {
                let title = task.title.clone();
                self.peek = Some(Viewer {
                    title,
                    files: Vec::new(),
                    file: 0,
                    id: request,
                    book: Book::Opening,
                    index: 0,
                    pages: BTreeMap::new(),
                    decoding: None,
                    fit: Fit::Window,
                    zoom: 1.0,
                });
                Task::future(async move {
                    let result = spawn_blocking(move || peek::present(files)).await.unwrap_or_else(|e| Err(e.into()));
                    Message::PeekFound { id: request, result }
                })
            }
            Err(why) => {
                self.error = Some(why.to_string());
                Task::none()
            }
        }
    }

    pub fn peek_found(&mut self, id: u64, result: Result<Vec<PathBuf>>) -> Task<Message> {
        let Some(viewer) = self.peek.as_mut().filter(|v| v.id == id) else { return Task::none() };
        match result {
            Ok(files) => {
                viewer.files = files;
                self.peek_file(0)
            }
            Err(why) => {
                viewer.book = Book::Failed(why.to_string());
                Task::none()
            }
        }
    }

    pub fn peek_file(&mut self, file: usize) -> Task<Message> {
        let id = self.next_id();
        let Some(viewer) = &mut self.peek else { return Task::none() };
        let Some(path) = viewer.files.get(file).cloned() else { return Task::none() };
        (viewer.file, viewer.id, viewer.book) = (file, id, Book::Opening);
        (viewer.index, viewer.decoding) = (0, None);
        viewer.pages.clear();
        Task::future(async move { Message::PeekOpened { id, result: Peek::open(path).await } })
    }

    pub fn peek_opened(&mut self, id: u64, result: Result<Peek>) -> Task<Message> {
        let Some(viewer) = self.peek.as_mut().filter(|v| v.id == id) else { return Task::none() };
        viewer.book = match result {
            Ok(book) => Book::Open(book),
            Err(e) => Book::Failed(format!("{e:#}")),
        };
        viewer.decode()
    }

    pub fn peek_page(&mut self, id: u64, index: usize, page: Page) -> Task<Message> {
        let Some(viewer) = self.peek.as_mut().filter(|v| v.id == id) else { return Task::none() };
        viewer.decoding = None;
        // It may have been turned past meanwhile
        if index.abs_diff(viewer.index) <= 1 {
            viewer.pages.insert(index, page);
        }
        viewer.decode()
    }

    pub fn turn(&mut self, turn: Turn) -> Task<Message> {
        let Some(viewer) = &mut self.peek else { return Task::none() };
        if !viewer.turn(turn) {
            return Task::none();
        }
        let top = operation::scroll_to(PAGE, scrollable::AbsoluteOffset { x: 0.0, y: 0.0 });
        Task::batch([top, viewer.decode()])
    }

    pub fn fit(&mut self, fit: Fit) {
        if let Some(viewer) = &mut self.peek {
            (viewer.fit, viewer.zoom) = (fit, 1.0);
        }
    }

    pub fn zoom(&mut self, zoom: Zoom) {
        if let Some(viewer) = &mut self.peek {
            viewer.zoom(zoom);
        }
    }
}

/// The page is on `canvas`, which is dark whatever the colors around it are
pub fn view(viewer: &Viewer, canvas: Theme) -> Element<'_, Action> {
    let small = |label, action: Option<Action>| {
        button(text(label).size(theme::LABEL)).padding(theme::CONTROL).style(theme::secondary).on_press_maybe(action)
    };
    let fit = |label, fit| {
        let style = theme::nav(viewer.fit == fit);
        button(text(label).size(theme::LABEL)).padding(theme::CONTROL).style(style).on_press(Action::Fit(fit))
    };
    let mut header =
        row![container(text(&viewer.title).size(theme::HEADING).wrapping(text::Wrapping::None)).clip(true).width(Fill)];
    if viewer.files.len() > 1 {
        let files = viewer.files.iter().enumerate().map(|(index, path)| {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            File { index, name }
        });
        let files: Vec<File> = files.collect();
        let open = files.get(viewer.file).cloned();
        header = header.push(
            pick_list(files, open, |file| Action::PeekFile(file.index)).style(theme::picker).text_size(theme::LABEL).width(280),
        );
    }
    let header = header
        .push(fit("Fit window", Fit::Window))
        .push(fit("Fit width", Fit::Width))
        .push(small("-", Some(Action::Zoom(Zoom::Out))))
        .push(container(text(format!("{:.0}%", viewer.zoom * 100.0)).size(theme::LABEL)).center_x(44))
        .push(small("+", Some(Action::Zoom(Zoom::In))))
        .push(space().width(8))
        .push(small("Close", Some(Action::ClosePeek)));

    let count = viewer.count();
    let turn = |label, turn, possible: bool| small(label, possible.then_some(Action::Turn(turn)));
    let place = if count > 0 { format!("{} / {count}", viewer.index + 1) } else { String::new() };
    let about = text(about(viewer)).size(theme::CAPTION).style(theme::muted);
    let footer = row![
        turn("Previous", Turn::Previous, viewer.index > 0),
        container(column![text(place).size(theme::BODY), about].spacing(theme::XXS).align_x(Center)).center_x(Fill),
        turn("Next", Turn::Next, viewer.index + 1 < count),
    ];
    column![
        container(header.spacing(theme::S).align_y(Center)).padding([theme::S, theme::L]).style(theme::bar),
        themer(Some(canvas), container(page(viewer)).style(theme::page)).text_color(|canvas| canvas.palette().text),
        container(footer.align_y(Center)).padding([theme::S, theme::L]).style(theme::bar),
    ]
    .into()
}

/// Name, dimensions, format and size of the page shown, as far as they are known
fn about(viewer: &Viewer) -> String {
    let Book::Open(book) = &viewer.book else { return String::new() };
    let Some(page) = book.pages.get(viewer.index) else { return String::new() };
    let mut facts = vec![page.name.rsplit('/').next().unwrap_or_default().to_string()];
    if let Some(info) = viewer.pages.get(&viewer.index).and_then(|p| p.info) {
        facts.push(format!("{} x {}", info.width, info.height));
        facts.push(format!("{:?}", info.format).to_uppercase());
    }
    facts.push(download::size(page.size));
    facts.join(" · ")
}

fn page(viewer: &Viewer) -> Element<'_, Action> {
    let failed =
        |what, why: &str| center(text(format!("{what}: {why}")).size(theme::BODY).style(theme::danger)).padding(theme::XL).into();
    let page = match (&viewer.book, viewer.pages.get(&viewer.index)) {
        (Book::Opening, _) => return center(text("Opening the file…").size(theme::BODY).style(theme::muted)).into(),
        (Book::Failed(why), _) => return failed("Cannot open the file", why),
        (Book::Open(_), None) => return center(text("Loading the page…").size(theme::BODY).style(theme::muted)).into(),
        (Book::Open(_), Some(page)) => page,
    };
    let (handle, info) = match (&page.image, page.info) {
        (Ok(handle), Some(info)) => (handle, info),
        (Ok(_), None) => return failed("Cannot show this page", "its size is not known"),
        (Err(why), _) => return failed("Cannot show this page", why),
    };
    let image_size = Size::new(info.width as f32, info.height as f32);
    responsive(move |area| {
        let size = scaled(image_size, area, viewer.fit, viewer.zoom);
        let page = image(handle).content_fit(ContentFit::Fill).width(size.width).height(size.height);
        // In the middle of the window, if it is smaller
        let page = container(page).center_x(size.width.max(area.width)).center_y(size.height.max(area.height));
        let both = scrollable::Direction::Both { vertical: Default::default(), horizontal: Default::default() };
        scrollable(page).id(PAGE).direction(both).width(Fill).height(Fill).into()
    })
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_fit_the_window_or_its_width() {
        let (page, area) = (Size::new(1000.0, 2000.0), Size::new(500.0, 500.0));
        assert_eq!(scaled(page, area, Fit::Window, 1.0), Size::new(250.0, 500.0));
        assert_eq!(scaled(page, area, Fit::Width, 1.0), Size::new(500.0, 1000.0));
        assert_eq!(scaled(page, area, Fit::Window, 2.0), Size::new(500.0, 1000.0));
    }

    #[test]
    fn keys_turn_and_zoom() {
        let does = |key: Key| format!("{:?}", on_key(&key));
        for (key, action) in [
            (Key::Named(Named::ArrowLeft), Action::Turn(Turn::Previous)),
            (Key::Character("k".into()), Action::Turn(Turn::Previous)),
            (Key::Named(Named::ArrowRight), Action::Turn(Turn::Next)),
            (Key::Character("j".into()), Action::Turn(Turn::Next)),
            (Key::Named(Named::Space), Action::Turn(Turn::Next)),
            (Key::Named(Named::Home), Action::Turn(Turn::First)),
            (Key::Named(Named::End), Action::Turn(Turn::Last)),
            (Key::Character("+".into()), Action::Zoom(Zoom::In)),
            (Key::Character("-".into()), Action::Zoom(Zoom::Out)),
            (Key::Character("0".into()), Action::Zoom(Zoom::Reset)),
        ] {
            assert_eq!(does(key), format!("{:?}", Some(action)));
        }
        assert!(on_key(&Key::Character("x".into())).is_none());
    }
}
