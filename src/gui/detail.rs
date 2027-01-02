//! One comic, beside the results in Browse or else in a dialog: what its page and ComicVine say,
//! and which of its books to download.

use super::browse;
use super::state::{Action, App, Message, View};
use super::theme;
use crate::books::{self, BookPicker};
use crate::comicvine::Confidence;
use crate::download::{DownloadOptions, DownloadTask};
use crate::info::{self, VineAnswer, VineState};
use crate::ownership::Owned;
use crate::peek::{self, Peek};
use crate::scraper::{self, ComicDetails, ComicResult};
use anyhow::Result;
use iced::widget::{Button, Column, button, checkbox, column, container, image, responsive, row, scrollable, space, text};
use iced::{Center, ContentFit, Element, Fill, Length, Shrink, Task, task};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::task::spawn_blocking;

/// How many pages the strip has, and how high they are
const STRIP: usize = 4;
const STRIP_HEIGHT: u32 = 110;
/// Below this height, all of the comic beside the results scrolls
const SHORT: f32 = 260.0;

pub enum Page {
    Loading,
    Ready(ComicDetails),
    Failed(String),
}

pub struct Detail {
    pub comic: ComicResult,
    pub owned: Option<Owned>,
    page: Page,
    /// Set if the page has several books
    pub picker: Option<BookPicker>,
    pub vine: VineState,
    /// Only answers to this request count
    request: u64,
    /// The download that waits for the choice of books
    waiting: Option<u64>,
    /// Set if it was downloaded and its pages can be looked at
    pub strip: Option<Strip>,
    /// Dropping them stops the requests, as another comic is opened with every click
    _lookup: Option<task::Handle>,
    _fetch: Option<task::Handle>,
}

/// The first pages of a finished download
pub struct Strip {
    pub download: u64,
    /// None until they are read
    pub pages: Option<Vec<image::Handle>>,
    _task: task::Handle,
}

/// The first pages of the first of `files` that is there, as far as they decode
async fn first_pages(files: Vec<PathBuf>) -> Vec<image::Handle> {
    let files = spawn_blocking(move || peek::present(files)).await.ok().and_then(Result::ok).unwrap_or_default();
    let Some(file) = files.into_iter().next() else { return Vec::new() };
    let Ok(book) = Peek::open(file).await else { return Vec::new() };
    let mut pages = Vec::new();
    for index in 0..STRIP {
        // Twice as large as shown, for screens that are scaled
        if let Some(page) = book.thumbnail(index, 2 * STRIP_HEIGHT, 2 * STRIP_HEIGHT).await {
            let pixels = page.into_rgba8();
            pages.push(image::Handle::from_rgba(pixels.width(), pixels.height(), pixels.into_raw()));
        }
    }
    pages
}

impl Detail {
    /// The listing's cover, which is in memory already, or else the page's
    pub fn cover_url(&self) -> Option<&str> {
        self.comic.thumbnail_url.as_deref().or(match &self.page {
            Page::Ready(details) => details.cover_url.as_deref(),
            _ => None,
        })
    }

    fn show(&mut self, details: ComicDetails) {
        if details.groups.len() > 1 {
            let mut page = DownloadTask::new(0, self.comic.title.clone(), self.comic.page_url.clone());
            page.groups.clone_from(&details.groups);
            self.picker = Some(BookPicker::new(&page));
        }
        self.page = Page::Ready(details);
    }

    fn vine_key(comic: &ComicResult) -> (String, String) {
        (comic.page_url.clone(), comic.title.clone())
    }
}

impl App {
    pub fn open_comic(&mut self, index: usize) -> Task<Message> {
        let Some(comic) = self.browse.comics.get(index).cloned() else { return Task::none() };
        let open = self.detail.as_ref().filter(|d| !matches!(d.page, Page::Failed(_)));
        if open.is_some_and(|d| d.comic.page_url == comic.page_url) {
            return Task::none();
        }
        self.open_detail(comic, None)
    }

    pub fn choose_books(&mut self, id: u64) -> Task<Message> {
        let Some(task) = self.downloads.iter().find(|t| t.id == id) else { return Task::none() };
        let comic = ComicResult { title: task.title.clone(), page_url: task.url.clone(), ..ComicResult::default() };
        self.open_detail(comic, Some(id))
    }

    fn open_detail(&mut self, comic: ComicResult, waiting: Option<u64>) -> Task<Message> {
        let mut vine = VineState::default();
        let (mut lookup, mut handle) = (Task::none(), None);
        if let Some(client) = self.vine.clone() {
            let (id, comic) = (self.next_id(), comic.clone());
            vine.start(id);
            if let Some(answer) = self.vine_answers.get(&Detail::vine_key(&comic)) {
                vine.finish(id, Ok(answer.clone()));
            } else {
                let look = async move { Message::Vine { id, result: info::lookup(&client, &comic).await } };
                let (task, look) = Task::future(look).abortable();
                (lookup, handle) = (task, Some(look.abort_on_drop()));
            }
        }
        let owned = self.owned(&comic.title, &comic.page_url);
        // A download that waits for a choice needs the books as they are now
        let known = self.pages.get(&comic.page_url).filter(|_| waiting.is_none()).cloned();
        let mut detail = Detail {
            comic,
            owned,
            page: Page::Loading,
            picker: None,
            vine,
            request: 0,
            waiting,
            strip: None,
            _lookup: handle,
            _fetch: None,
        };
        let page = match known {
            Some(details) => {
                detail.show(details);
                self.detail = Some(detail);
                self.load_covers()
            }
            None => {
                self.detail = Some(detail);
                self.fetch_details()
            }
        };
        Task::batch([page, lookup, self.load_strip()])
    }

    /// Read the first pages of the open comic, if it was downloaded, unless they are there. Called
    /// again as it becomes known which downloads have pages.
    pub fn load_strip(&mut self) -> Task<Message> {
        let Some(detail) = &mut self.detail else { return Task::none() };
        let has_pages = |t: &&DownloadTask| t.url == detail.comic.page_url && self.peekable.contains(&t.id);
        let last = self.downloads.iter().rev().find(has_pages).and_then(|t| Some((t.id, peek::files(t).ok()?)));
        let Some((download, files)) = last else {
            detail.strip = None;
            return Task::none();
        };
        if detail.strip.as_ref().is_some_and(|s| s.download == download) {
            return Task::none();
        }
        let read = async move { Message::Strip { download, pages: first_pages(files).await } };
        let (task, handle) = Task::future(read).abortable();
        detail.strip = Some(Strip { download, pages: None, _task: handle.abort_on_drop() });
        task
    }

    pub fn fetch_details(&mut self) -> Task<Message> {
        let id = self.next_id();
        let Some(detail) = &mut self.detail else { return Task::none() };
        detail.page = Page::Loading;
        detail.request = id;
        let (client, url) = (self.client.clone(), detail.comic.page_url.clone());
        let fetch = async move { Message::Details { id, result: scraper::get_details(&client, &url).await } };
        let (task, handle) = Task::future(fetch).abortable();
        detail._fetch = Some(handle.abort_on_drop());
        task
    }

    pub fn show_details(&mut self, id: u64, result: Result<ComicDetails>) -> Task<Message> {
        let Some(detail) = self.detail.as_mut().filter(|d| d.request == id) else { return Task::none() };
        match result {
            Ok(details) => {
                self.pages.insert(detail.comic.page_url.clone(), details.clone());
                detail.show(details);
            }
            Err(e) => detail.page = Page::Failed(format!("{e:#}")),
        }
        // Its page may name a cover that the listing did not
        self.load_covers()
    }

    /// Keep the answer for the session too, unless it is an error or for a comic opened before
    pub fn show_vine(&mut self, id: u64, result: Result<VineAnswer>) {
        let Some(detail) = self.detail.as_mut().filter(|d| d.vine.awaits(id)) else { return };
        if let Ok(answer) = &result {
            self.vine_answers.insert(Detail::vine_key(&detail.comic), answer.clone());
        }
        detail.vine.finish(id, result);
    }

    /// The ticked books that are not on their way already
    fn books(&self, url: &str, picker: &BookPicker) -> Vec<String> {
        picker.chosen().into_iter().filter(|book| self.in_progress(url, Some(book)).is_none()).collect()
    }

    /// How many downloads the button starts
    fn chosen(&self, detail: &Detail) -> usize {
        let url = &detail.comic.page_url;
        match (&detail.page, &detail.picker) {
            (_, Some(picker)) => self.books(url, picker).len(),
            // One that waits for a choice is taken over
            (Page::Ready(_), None) if self.in_progress(url, None).is_some_and(|t| !t.is_choosing()) => 0,
            (Page::Ready(details), None) => details.groups.len(),
            _ => 0,
        }
    }

    /// The selected comics that are not on their way, as they are listed
    pub fn queueable(&self) -> impl Iterator<Item = &ComicResult> {
        let busy: HashSet<&str> = self.downloads.iter().filter(|t| t.is_unfinished()).map(|t| t.url.as_str()).collect();
        self.browse.comics.iter().filter(move |c| self.browse.selection.has(c) && !busy.contains(c.page_url.as_str()))
    }

    /// Queue the selected comics as a whole, but for those that are on their way. If the page of
    /// one has several books, its download asks for a choice.
    pub fn queue_selected(&mut self) -> Task<Message> {
        let comics: Vec<_> = self.queueable().cloned().collect();
        if comics.is_empty() {
            return Task::none();
        }
        for comic in comics {
            let task = self.new_download(comic);
            self.downloads.push(task);
        }
        self.browse.selection.clear();
        self.record(&[]);
        self.start_downloads()
    }

    fn new_download(&mut self, comic: ComicResult) -> DownloadTask {
        let (id, ComicResult { title, page_url, thumbnail_url, .. }) = (self.next_id(), comic);
        let options = self.options_for(&page_url, self.config.output_dir.clone(), None);
        DownloadTask::queued(id, title, page_url, options).with_cover(thumbnail_url)
    }

    /// Queue the open comic, or its ticked books. In Browse it stays open, with nothing ticked.
    pub fn download(&mut self) -> Task<Message> {
        if self.detail.as_ref().is_none_or(|d| self.chosen(d) == 0) {
            return Task::none();
        }
        let Some(mut detail) = self.detail.take() else { return Task::none() };
        let books = detail.picker.as_ref().map(|picker| self.books(&detail.comic.page_url, picker));
        // One that was cancelled or removed since is no longer waiting. Opened from the results,
        // this is also the choice that a download of the same page waits for.
        let choosing = |t: &DownloadTask| t.is_choosing() && t.url == detail.comic.page_url;
        let waiting = self.downloads.iter().position(|t| Some(t.id) == detail.waiting && t.is_choosing());
        let page = match waiting.or_else(|| self.downloads.iter().position(choosing)) {
            Some(index) => self.downloads.remove(index),
            None => self.new_download(detail.comic.clone()),
        };
        match books {
            Some(books) => {
                let tasks = books::split(&page, books, &mut self.last_id);
                self.downloads.extend(tasks);
            }
            // The page has a single book by now
            None => {
                // Its flag may still be set, if it was paused as it found the books
                let options = DownloadOptions { keep_partial: Arc::default(), ..page.options };
                let task = DownloadTask::queued(page.id, page.title, page.url, options);
                self.downloads.push(task.with_cover(page.cover));
            }
        }
        if self.view == View::Browse {
            if let Some(picker) = &mut detail.picker {
                picker.ticked.fill(false);
            }
            detail.waiting = None;
            self.detail = Some(detail);
        }
        self.record(&[]);
        self.start_downloads()
    }

    pub fn options_for(&self, url: &str, output_dir: String, folder: Option<String>) -> DownloadOptions {
        let options = DownloadOptions::new(&self.config, self.vine.clone(), self.extractor, url, output_dir, folder);
        DownloadOptions { resumable: true, limit: self.speed_limit.clone(), segments: self.segments.clone(), ..options }
    }
}

/// In a dialog
pub fn view<'a>(app: &'a App, detail: &'a Detail) -> Element<'a, Action> {
    let cover = container(browse::cover(app, detail.cover_url())).width(230).height(350);
    let facts = column![text(&detail.comic.title).size(theme::TITLE), facts(app, detail)].spacing(theme::M);
    // Room for the scrollbar
    let facts = scrollable(container(facts).padding(iced::padding::right(theme::M))).width(Fill).height(Fill);
    let body = row![cover, facts].spacing(theme::XL).height(Fill);
    let buttons = row![
        space().width(Fill),
        button(text("Close").size(theme::BODY)).padding(theme::LARGE).style(theme::secondary).on_press(Action::CloseDetail),
        start(app, detail, Shrink),
    ];
    container(column![body, buttons.spacing(theme::S)].spacing(theme::L))
        .padding(theme::XL)
        .max_width(940)
        .max_height(720)
        .style(theme::elevated)
        .into()
}

/// The button in the corner of what is closed with it
pub fn close<'a>(action: Action) -> Button<'a, Action> {
    button(text("×").size(theme::HEADING)).padding([theme::XXS, theme::S]).style(theme::secondary).on_press(action)
}

/// Beside the results
pub fn inspector<'a>(app: &'a App, detail: &'a Detail) -> Element<'a, Action> {
    let header =
        row![text("Details").size(theme::LABEL).style(theme::muted).width(Fill), close(Action::CloseDetail)].align_y(Center);
    let body = responsive(move |size| {
        // Room for the scrollbar
        let scrolled = |content| scrollable(container(content).padding(iced::padding::right(theme::M))).width(Fill).height(Fill);
        let (about, buttons) = (overview(app, detail), buttons(app, detail));
        // Where the buttons would leave no room for the rest, they scroll with it
        match size.height < SHORT {
            true => scrolled(column![buttons, about].spacing(theme::M)).into(),
            false => column![scrolled(about), buttons].spacing(theme::S).into(),
        }
    });
    let panel = container(column![header, body].spacing(theme::S)).padding(theme::M).height(Fill).style(theme::bar);
    row![theme::line().width(1).height(Fill), panel].width(browse::INSPECTOR).into()
}

fn overview<'a>(app: &'a App, detail: &'a Detail) -> Column<'a, Action> {
    let comic = &detail.comic;
    let cover = container(browse::cover(app, detail.cover_url())).width(Fill).height(280);
    let mut about = column![cover, text(&comic.title).size(theme::HEADING)].spacing(theme::M);
    if let Some(download) = browse::shown_download(app, comic) {
        about = about.push(column![row![download.label()], download.bar(6.0)].spacing(theme::S));
    }
    about.push(detail.strip.as_ref().map(strip)).push(facts(app, detail))
}

fn buttons<'a>(app: &App, detail: &Detail) -> Column<'a, Action> {
    let more = app.comic_actions(&detail.comic.page_url).into_iter().map(|(label, action)| {
        button(text(label).size(theme::LABEL)).padding(theme::CONTROL).style(theme::secondary).on_press_maybe(action).into()
    });
    column![start(app, detail, Fill), row(more).spacing(theme::S).wrap().vertical_spacing(theme::S)].spacing(theme::S)
}

/// The first pages, and the way to all of them
fn strip(strip: &Strip) -> Element<'_, Action> {
    let height = STRIP_HEIGHT as f32;
    let pages: Element<'_, Action> = match &strip.pages {
        None => {
            let page = || container(space()).width(Fill).height(height).style(theme::skeleton).into();
            row((0..STRIP).map(|_| page())).spacing(theme::S).into()
        }
        Some(pages) if pages.is_empty() => muted("They cannot be shown here. View pages says why.").into(),
        Some(pages) => {
            let page = |page| {
                image(page).content_fit(ContentFit::Contain).border_radius(theme::RADIUS_SMALL).width(Fill).height(height).into()
            };
            row(pages.iter().map(page)).spacing(theme::S).into()
        }
    };
    let open = button(text("View pages").size(theme::LABEL))
        .padding(theme::CONTROL)
        .style(theme::secondary)
        .on_press(Action::Peek(strip.download));
    let title = row![heading("First pages").width(Fill), open].align_y(Center);
    column![title, pages].spacing(theme::S).into()
}

/// The button that starts the download, or says why there is nothing to start
fn start<'a>(app: &App, detail: &Detail, width: Length) -> Button<'a, Action> {
    let chosen = app.chosen(detail);
    let queued = app.in_progress(&detail.comic.page_url, None);
    let label = match (chosen, &detail.picker) {
        (0, None) if queued.is_some_and(DownloadTask::is_paused) => "Paused".to_string(),
        (0, None) if queued.is_some() => "Already queued".to_string(),
        (0, Some(_)) => "Tick a book to download".to_string(),
        (n, Some(_)) if n > 1 => format!("Download {n} books"),
        _ => "Download".to_string(),
    };
    let start = (chosen > 0).then_some(Action::Download);
    button(text(label).size(theme::BODY).width(width).align_x(Center))
        .padding(theme::LARGE)
        .style(theme::primary)
        .on_press_maybe(start)
}

/// All that is known of it beside its title
fn facts<'a>(app: &'a App, detail: &'a Detail) -> Column<'a, Action> {
    let mut facts = column![].spacing(theme::M);
    if let Some(owned) = &detail.owned {
        let reason = text(&owned.reason).size(theme::LABEL).style(theme::muted);
        facts = facts.push(row![browse::badge(owned), reason].spacing(theme::S).align_y(Center));
    }
    let listed = Some(browse::known(&detail.comic)).filter(|known| !known.is_empty()).map(muted);
    facts = match &detail.page {
        // The facts, and a synopsis
        Page::Loading => facts.push(listed).push(waiting(&[6, 9, 9, 7])),
        Page::Failed(why) => {
            let retry = button(text("Try again").size(theme::LABEL)).style(theme::secondary).on_press(Action::RetryDetails);
            let why = text(format!("Cannot load the page: {why}")).size(theme::BODY).style(theme::danger);
            facts.push(listed).push(why).push(retry)
        }
        Page::Ready(details) => facts.push(about(details)),
    };
    facts = facts.push(comicvine(app, &detail.vine));
    if let Some(picker) = &detail.picker {
        facts = facts.push(checklist(app, &detail.comic.page_url, picker));
    }
    facts
}

fn muted<'a>(line: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(line).size(theme::LABEL).style(theme::muted)
}

/// Bars in place of lines of text, each over so many tenths of the width
fn waiting<'a>(lines: &[u16]) -> Element<'a, Action> {
    column(lines.iter().map(|tenths| browse::waiting_text(*tenths, 18.0).into())).spacing(theme::S).into()
}

fn heading<'a>(line: &'a str) -> text::Text<'a> {
    text(line).size(theme::BODY).style(theme::accent)
}

fn about(details: &ComicDetails) -> Element<'_, Action> {
    let facts =
        [("Year", &details.year), ("Size", &details.file_size), ("Language", &details.language), ("Format", &details.format)];
    let facts: Vec<String> = facts.iter().filter_map(|(name, fact)| Some(format!("{name}: {}", fact.as_ref()?))).collect();
    let mut about = column![muted(facts.join(" · "))].spacing(theme::S);
    if !details.synopsis.is_empty() {
        about = about.push(text(&details.synopsis).size(theme::BODY));
    }
    if !details.contained_issues.is_empty() {
        about = about.push(muted(format!("Contains: {}", details.contained_issues.join(", "))));
    }
    if details.groups.is_empty() {
        about = about
            .push(text("This page has no downloads. Open page shows it in the browser.").size(theme::BODY).style(theme::danger));
    }
    about.into()
}

fn comicvine<'a>(app: &App, state: &'a VineState) -> Element<'a, Action> {
    let mut section = column![heading("ComicVine")].spacing(theme::S);
    if app.vine.is_none() {
        return section.push(muted("Off. Turn it on in the settings, with an API key.")).into();
    }
    if state.loading {
        // The volume, what is known of it, and the issue
        return section.push(waiting(&[5, 6, 4, 3, 7])).into();
    }
    if let Some(note) = &state.note {
        section = section.push(muted(note));
    }
    let Some(found) = state.matches.first() else { return section.into() };
    let name = match found.start_year {
        Some(year) => format!("{} ({year})", found.name),
        None => found.name.clone(),
    };
    let sure = match found.confidence() {
        Confidence::High => "good match",
        Confidence::Medium => "likely match",
        Confidence::Low => "doubtful match",
    };
    let issues = format!("{} issues", found.issue_count);
    let line: Vec<&str> = found.publisher.as_deref().into_iter().chain([issues.as_str(), sure]).collect();
    section = section.push(text(name).size(theme::BODY)).push(muted(line.join(" · ")));
    if let Some(meta) = &state.meta {
        let people = |names: &[String]| (!names.is_empty()).then(|| names.join(", "));
        let facts = [
            ("Issue title", meta.title.clone()),
            ("Date", meta.date.clone()),
            ("Writers", people(&meta.writers)),
            ("Pencillers", people(&meta.pencillers)),
            ("Characters", people(&meta.characters)),
        ];
        for (name, fact) in facts {
            section = section.push(fact.map(|fact| muted(format!("{name}: {fact}"))));
        }
        if !meta.summary.is_empty() {
            section = section.push(text(&meta.summary).size(theme::BODY));
        }
    }
    section.into()
}

fn checklist<'a>(app: &App, url: &str, picker: &'a BookPicker) -> Element<'a, Action> {
    let all =
        button(text("All or none").size(theme::LABEL)).padding(theme::CONTROL).style(theme::secondary).on_press(Action::TickAll);
    let title = heading("Books on this page");
    let mut list = column![row![title, all].spacing(theme::M).align_y(Center)].spacing(theme::S);
    let mut under = "";
    for (index, (group, ticked)) in picker.groups.iter().zip(&picker.ticked).enumerate() {
        if group.heading != under {
            under = &group.heading;
            list = list.push(muted(under));
        }
        let tick = match app.in_progress(url, Some(&group.title)) {
            Some(task) => checkbox(false).label(format!("{} – {}", group.name(), task.status)),
            None => checkbox(*ticked).label(group.name()).on_toggle(move |_| Action::Tick(index)),
        };
        let tick = tick.text_size(theme::BODY);
        list = list.push(tick);
    }
    list.into()
}
