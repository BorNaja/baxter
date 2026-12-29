//! The Browse view: feeds, search, filters and the results, as a list, pages of
//! covers, or one grid that grows as it is scrolled.

use super::state::{Action, App, Cover, Message, View};
use super::theme;
use super::title::title;
use crate::config::{AppConfig, ViewMode};
use crate::download::{DownloadStatus, DownloadTask};
use crate::filter;
use crate::ownership::{Owned, Source};
use crate::scraper::{self, Batch, ComicResult, FeedSource};
use anyhow::Result;
use iced::widget::{
    Row, button, center, column, container, grid, image, opaque, operation, responsive, row, scrollable, sensor, space, stack,
    text, text_input, tooltip,
};
use iced::{Center, ContentFit, Element, Fill, FillPortion, Task, Theme, task};
use std::collections::HashSet;
use std::ops::Range;
use std::time::{Duration, Instant};

/// Comics on a page of the grid, also the least that scrolling adds
const GRID_PAGE: usize = 12;
/// Comics on a page of the list
const LIST_PAGE: usize = 24;
const RESULTS: &str = "results";
pub const SEARCH: &str = "search";
/// How far below the window the end may be, in pixels, when more is loaded
const NEAR_END: f32 = 500.0;
/// Below this width the search gets a row of its own
const NARROW: f32 = 960.0;
/// How high a line of a title is
const TITLE_LINE: f32 = 18.2;
/// How high the content of a line of the list is, which its button needs
const LINE: f32 = 24.0;
/// How wide the button of a comic is, whatever it says, so that nothing moves as that changes
const START: f32 = 96.0;
/// A second click on that button within this time belongs to the first
pub const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// The earliest year, and the lowest and highest issue
type Filters = [Option<u32>; 3];

/// Comics on their way
pub struct Load {
    id: u64,
    feed: FeedSource,
    filters: Filters,
    /// They replace those that are there
    fresh: bool,
    /// The page to turn to
    page: usize,
    _task: task::Handle,
}

pub struct Browse {
    pub view: ViewMode,
    /// The feed that is shown, with which filters
    feed: FeedSource,
    filters: Filters,
    /// All that was fetched of the feed. Pages are parts of it, so turning back needs
    /// no request.
    pub comics: Vec<ComicResult>,
    /// For each comic
    owned: Vec<Option<Owned>>,
    /// The page of the site to go on from
    next: u32,
    /// The feed has nothing past `comics`
    end: bool,
    /// The page shown, from 1; 0 before anything is loaded
    page: usize,
    /// The load that last brought comics
    grown: u64,
    pub loading: Option<Load>,
    /// How far down the results are scrolled, in pixels
    offset: f32,
    /// The first comic on screen
    top: usize,
    /// The comics on screen and around it, whose covers are loaded
    near: Range<usize>,
    pub query: String,
    /// The text of the filters
    pub typed: [String; 3],
    pub filters_open: bool,
    /// The page whose button was last clicked, and when
    pub clicked: Option<(String, Instant)>,
    /// When a dialog over the results was last answered
    pub uncovered: Option<Instant>,
}

impl Browse {
    pub fn new(config: &AppConfig) -> Self {
        Self {
            view: config.view,
            feed: FeedSource::Latest,
            filters: Filters::default(),
            comics: Vec::new(),
            owned: Vec::new(),
            next: 1,
            end: false,
            page: 0,
            grown: 0,
            loading: None,
            offset: 0.0,
            top: 0,
            near: 0..0,
            query: String::new(),
            typed: Self::saved_filters(config),
            filters_open: false,
            clicked: None,
            uncovered: None,
        }
    }

    fn saved_filters(config: &AppConfig) -> [String; 3] {
        [config.date, config.min, config.max].map(|n| n.map(|n| n.to_string()).unwrap_or_default())
    }

    pub fn type_filter(&mut self, index: usize, value: String) {
        if value.len() <= 6 && value.bytes().all(|b| b.is_ascii_digit()) {
            self.typed[index] = value;
        }
    }

    /// Whether a click on the button of the comic at `url` is the second of a double click. It must
    /// not undo what the first one did, as the button queues and cancels in turn.
    pub fn is_double_click(&mut self, url: &str) -> bool {
        let double = self.clicked.as_ref().is_some_and(|(last, at)| last == url && at.elapsed() < DOUBLE_CLICK);
        // Also of the second one, as a third may follow it
        self.clicked = Some((url.to_string(), Instant::now()));
        double
    }

    /// Whether a click may be the second one of a double click that closed a dialog over the results
    pub fn is_just_uncovered(&self) -> bool {
        self.uncovered.is_some_and(|at| at.elapsed() < DOUBLE_CLICK)
    }

    /// The feed on its way, or else the one shown
    fn target(&self) -> &FeedSource {
        self.loading.as_ref().map_or(&self.feed, |l| &l.feed)
    }

    /// How many filters the comics shown, or on their way, had to pass
    fn filter_count(&self) -> usize {
        self.loading.as_ref().map_or(&self.filters, |l| &l.filters).iter().flatten().count()
    }

    fn page_size(&self) -> usize {
        if self.view == ViewMode::List { LIST_PAGE } else { GRID_PAGE }
    }

    /// The comics of this page, or all of them if they scroll
    pub fn shown(&self) -> Range<usize> {
        let len = self.comics.len();
        match self.view {
            ViewMode::Scroll => 0..len,
            _ => (self.page.saturating_sub(1) * self.page_size()).min(len)..(self.page * self.page_size()).min(len),
        }
    }

    /// The comics to draw, and how many placeholders to draw after them for those on their
    /// way. A page of which nothing is there yet has only placeholders.
    pub fn drawn(&self) -> (Range<usize>, usize) {
        let shown = self.shown();
        match &self.loading {
            None => (shown, 0),
            Some(load) if load.fresh || load.page != self.page => (0..0, self.page_size()),
            // They are added below the window, where a line says so
            Some(_) if self.view == ViewMode::Scroll && !shown.is_empty() => (shown, 0),
            Some(_) => {
                let rest = self.page_size() - shown.len();
                (shown, rest)
            }
        }
    }

    fn has_next(&self) -> bool {
        self.page > 0 && (!self.end || self.shown().end < self.comics.len())
    }

    /// Go to `page` if there is any of it, and to its top
    fn show_page(&mut self, page: usize) -> Task<Message> {
        if page > 1 && (page - 1) * self.page_size() >= self.comics.len() {
            return Task::none();
        }
        self.page = page;
        self.offset = 0.0;
        self.near = self.shown();
        self.top = self.near.start;
        self.scroll_back()
    }

    /// Scroll to where the results were, such as after another view was up
    pub fn scroll_back(&self) -> Task<Message> {
        operation::scroll_to(RESULTS, scrollable::AbsoluteOffset { x: 0.0, y: self.offset })
    }

    /// The covers to have in memory
    pub fn covers(&self) -> impl Iterator<Item = &str> {
        let near = if self.view == ViewMode::List { 0..0 } else { self.near.clone() };
        self.comics.get(near).unwrap_or_default().iter().filter_map(|c| c.thumbnail_url.as_deref())
    }
}

/// Which of `len` comics in rows of one height are on screen, or up to a screen away.
/// The results are `content` high, and `height` of that shows from `y` on.
fn near(y: f32, height: f32, content: f32, len: usize) -> Range<usize> {
    let at = |y: f32| y.max(0.0) / content.max(1.0) * len as f32;
    let end = (at(y + 2.0 * height).ceil() as usize).min(len);
    (at(y - height) as usize).min(end)..end
}

impl App {
    pub fn open_feed(&mut self, feed: FeedSource) -> Task<Message> {
        self.view = View::Browse;
        let filters = [0, 1, 2].map(|i| self.browse.typed[i].parse().ok());
        self.fetch_feed(feed, filters, true, 1)
    }

    pub fn search(&mut self) -> Task<Message> {
        match self.browse.query.trim() {
            "" => self.open_feed(FeedSource::Latest),
            query => self.open_feed(FeedSource::Search(query.to_string())),
        }
    }

    pub fn apply_filters(&mut self) -> Task<Message> {
        self.open_feed(self.browse.target().clone())
    }

    pub fn previous_page(&mut self) -> Task<Message> {
        if self.browse.page < 2 || self.browse.loading.is_some() || self.browse.view == ViewMode::Scroll {
            return Task::none();
        }
        let top = self.browse.show_page(self.browse.page - 1);
        Task::batch([top, self.load_covers()])
    }

    /// The next page, or the rest of this one if it came up short. Scrolling adds to it.
    pub fn next_page(&mut self) -> Task<Message> {
        let browse = &self.browse;
        if browse.loading.is_some() || !browse.has_next() {
            return Task::none();
        }
        let short = !browse.end && browse.comics.len() < browse.page * browse.page_size();
        match browse.view {
            ViewMode::Scroll => self.fetch_feed(browse.feed.clone(), browse.filters, false, 1),
            _ => self.turn_to(browse.page + usize::from(!short)),
        }
    }

    /// Show what there is of a page, and fetch what it lacks
    fn turn_to(&mut self, page: usize) -> Task<Message> {
        let browse = &mut self.browse;
        let shown = if page == browse.page { Task::none() } else { browse.show_page(page) };
        let whole = browse.end || browse.comics.len() >= page * browse.page_size();
        let rest = match whole {
            true => Task::none(),
            false => self.fetch_feed(self.browse.feed.clone(), self.browse.filters, false, page),
        };
        Task::batch([shown, self.load_covers(), rest])
    }

    /// Switch the view, and stay near the comic that is on top
    pub fn set_view(&mut self, view: ViewMode) -> Task<Message> {
        if view == self.browse.view {
            return Task::none();
        }
        self.browse.view = view;
        match self.browse.loading.take() {
            // It was to fill a page of another size
            Some(load) if load.fresh => return self.fetch_feed(load.feed, load.filters, true, 1),
            _ if self.browse.page == 0 => return Task::none(),
            _ => {}
        }
        let (top, len) = (self.browse.top, self.browse.comics.len());
        if view != ViewMode::Scroll {
            self.browse.page = 0;
            return self.turn_to(top / self.browse.page_size() + 1);
        }
        self.browse.page = 1;
        self.browse.near = top..(top + 2 * GRID_PAGE).min(len);
        // The height is not known yet. This far down, the comic is on screen.
        let y = top as f32 / len.max(1) as f32;
        let there = operation::snap_to(RESULTS, scrollable::RelativeOffset { x: 0.0, y });
        Task::batch([there, self.load_covers()])
    }

    /// The results show from `y` on, `height` of all their `content`
    pub fn scrolled(&mut self, y: f32, height: f32, content: f32) -> Task<Message> {
        let browse = &mut self.browse;
        let (shown, waiting) = browse.drawn();
        if shown.is_empty() {
            // Only placeholders, or nothing: the comics come back to where they were
            return Task::none();
        }
        browse.offset = y;
        let near = |height| {
            let near = near(y, height, content, shown.len() + waiting);
            (shown.start + near.start).min(shown.end)..(shown.start + near.end).min(shown.end)
        };
        browse.top = near(0.0).start;
        let near = near(height);
        if near == browse.near {
            return Task::none();
        }
        browse.near = near;
        self.load_covers()
    }

    /// Fetch comics until `page` is whole, instead of what is on its way. If `fresh`,
    /// from the start of the feed, or else from where the last ones ended.
    fn fetch_feed(&mut self, feed: FeedSource, filters: Filters, fresh: bool, page: usize) -> Task<Message> {
        let id = self.next_id();
        let browse = &self.browse;
        let (from, there) = if fresh { (1, &[][..]) } else { (browse.next, &browse.comics[..]) };
        let need = match browse.view {
            ViewMode::Scroll => GRID_PAGE,
            _ => (page * browse.page_size()).saturating_sub(there.len()),
        };
        // New posts push old ones onto the next page
        let seen: HashSet<String> = there.iter().map(|c| c.page_url.clone()).collect();
        let (client, source) = (self.client.clone(), feed.clone());
        let fetch = async move {
            let [year, min, max] = filters;
            let keep = |c: &ComicResult| filter::matches(&c.title, year, min, max);
            let result = scraper::gather(from, need, seen, keep, |page| scraper::fetch_feed(&client, &source, page)).await;
            Message::Feed { id, result }
        };
        let (task, handle) = Task::future(fetch).abortable();
        self.browse.loading = Some(Load { id, feed, filters, fresh, page, _task: handle.abort_on_drop() });
        task
    }

    /// An error leaves what is shown
    pub fn show_feed(&mut self, id: u64, result: Result<Batch>) -> Task<Message> {
        let Some(load) = self.browse.loading.take_if(|l| l.id == id) else { return Task::none() };
        let batch = match result {
            Ok(batch) => batch,
            Err(e) => {
                self.error = Some(format!("Cannot load {}: {e:#}", load.feed.label()));
                return self.browse.scroll_back();
            }
        };
        let browse = &mut self.browse;
        if !batch.comics.is_empty() {
            browse.grown = id;
        }
        (browse.next, browse.end) = (batch.next, batch.end);
        let scroll = if load.fresh {
            (browse.feed, browse.filters, browse.comics) = (load.feed, load.filters, batch.comics);
            browse.show_page(1)
        } else {
            browse.comics.extend(batch.comics);
            if load.page != browse.page {
                browse.show_page(load.page)
            } else {
                // The new ones are right below the window
                browse.near.end = browse.shown().end;
                // A dragged scrollbar keeps its place in relation to the height, which grew
                browse.scroll_back()
            }
        };
        self.mark_owned();
        Task::batch([scroll, self.load_covers()])
    }

    /// Take over what the settings now say about the results. What did not change there may
    /// differ here, as the user chose it for this session.
    pub fn reload_browse(&mut self, old: &AppConfig) -> Task<Message> {
        let mut tasks = Vec::new();
        if self.config.view != old.view {
            tasks.push(self.set_view(self.config.view));
        }
        let filters = Browse::saved_filters(&self.config);
        if filters != Browse::saved_filters(old) {
            self.browse.typed = filters;
            // Not the user's own search, so that the view stays
            let view = self.view;
            tasks.push(self.apply_filters());
            self.view = view;
        }
        Task::batch(tasks)
    }

    /// Look up anew which comics are owned
    pub fn mark_owned(&mut self) {
        self.browse.owned = self.browse.comics.iter().map(|c| self.owned(&c.title, &c.page_url)).collect();
    }
}

pub fn view(app: &App) -> Element<'_, Action> {
    responsive(|size| {
        let results = container(results(app)).height(Fill);
        column![controls(&app.browse, size.width < NARROW), results, status(&app.browse)].into()
    })
    .into()
}

fn controls(browse: &Browse, narrow: bool) -> Element<'_, Action> {
    let feeds = FeedSource::TABS.iter().map(|feed| {
        let style = theme::tab(browse.target() == feed);
        button(text(feed.label()).size(14)).padding([6, 12]).style(style).on_press(Action::Feed(feed.clone())).into()
    });
    let search = text_input("Search", &browse.query)
        .id(SEARCH)
        .on_input(Action::Query)
        .on_submit(Action::Search)
        .style(theme::input)
        .padding([7, 12])
        .size(14);
    let count = browse.filter_count();
    let label = if count > 0 { format!("Filters ({count})") } else { "Filters".to_string() };
    let toggle = button(text(label).size(14))
        .padding([6, 12])
        .style(theme::toggle(browse.filters_open, count > 0))
        .on_press(Action::ToggleFilters);
    let views = [("Scroll", ViewMode::Scroll), ("Grid", ViewMode::Grid), ("List", ViewMode::List)].map(|(label, view)| {
        let style = theme::nav(browse.view == view);
        button(text(label).size(13)).padding([6, 10]).style(style).on_press(Action::ViewAs(view)).into()
    });
    let (feeds, views) = (row(feeds).spacing(4), row(views).spacing(2));
    let mut controls = match narrow {
        false => column![row![feeds, search, toggle, views].spacing(14).align_y(Center)],
        true => {
            column![row![feeds, space().width(Fill), views].align_y(Center), row![search, toggle].spacing(14).align_y(Center)]
        }
    };
    if browse.filters_open {
        controls = controls.push(filters(browse));
    }
    controls.spacing(10).padding([12, 20]).into()
}

fn filters(browse: &Browse) -> Element<'_, Action> {
    let filter = |index: usize, hint: &'static str| {
        text_input(hint, &browse.typed[index])
            .on_input(move |value| Action::Filter(index, value))
            .on_submit(Action::ApplyFilters)
            .style(theme::input)
            .padding([5, 10])
            .size(13)
            .width(100)
    };
    let small = |label, action| button(text(label).size(13)).padding([5, 12]).style(theme::secondary).on_press(action);
    row![
        filter(0, "From year"),
        filter(1, "Issue from"),
        filter(2, "Issue to"),
        small("Apply", Action::ApplyFilters),
        small("Clear", Action::ClearFilters),
    ]
    .spacing(8)
    .align_y(Center)
    .into()
}

fn results(app: &App) -> Element<'_, Action> {
    let browse = &app.browse;
    let (shown, waiting) = browse.drawn();
    if browse.comics.is_empty() && waiting == 0 {
        let (note, act) = match (browse.page, browse.end) {
            (0, _) => ("Nothing loaded", Some(("Try again", Action::Feed(browse.feed.clone())))),
            (_, true) => ("No comics found", None),
            (_, false) => ("No comics match so far", Some(("Look further", Action::NextPage))),
        };
        let act = act.map(|(label, action)| button(label).style(theme::secondary).on_press(action));
        return center(column![text(note).style(theme::muted)].push(act).spacing(12).align_x(Center)).into();
    }
    let comics = browse.comics.iter().zip(&browse.owned).enumerate().skip(shown.start).take(shown.len());
    let mut content = match browse.view {
        ViewMode::List => {
            let lines = comics.map(|(index, (comic, owned))| line(app, index, comic, owned));
            column![column(lines.chain((0..waiting).map(|_| waiting_line()))).spacing(4)]
        }
        _ => {
            let cards = comics.map(|(index, (comic, owned))| card(app, index, comic, owned));
            let cards = cards.chain((0..waiting).map(|_| waiting_card()));
            column![grid(cards).fluid(220).spacing(14).height(grid::aspect_ratio(220, 390))]
        }
    };
    if browse.view == ViewMode::Scroll && waiting == 0 {
        content = content.push(more(browse));
    }
    scrollable(content.padding([4, 20]))
        .id(RESULTS)
        .on_scroll(|v| Action::Scrolled {
            y: v.absolute_offset().y,
            height: v.bounds().height,
            content: v.content_bounds().height,
        })
        .width(Fill)
        .height(Fill)
        .into()
}

/// The end of the scrolled results, which loads more as it comes near. After an error,
/// or if nothing new matched, that is left to its button.
fn more(browse: &Browse) -> Element<'_, Action> {
    let note = |line| text(line).size(13).style(theme::muted).into();
    let end: Element<'_, Action> = match (&browse.loading, browse.end) {
        (Some(_), _) => note("Loading..."),
        (None, true) => note("That is all"),
        (None, false) => button(text("Load more").size(13)).style(theme::secondary).on_press(Action::NextPage).into(),
    };
    sensor(container(end).center_x(Fill).center_y(56)).key(browse.grown).anticipate(NEAR_END).on_show(|_| Action::NextPage).into()
}

/// The year and size, as far as they are known
fn facts(comic: &ComicResult) -> Element<'_, Action> {
    let facts: Vec<&str> = [&comic.year, &comic.size].into_iter().flatten().map(String::as_str).collect();
    text(facts.join("  |  ")).size(12).style(theme::muted).into()
}

fn card<'a>(app: &'a App, index: usize, comic: &'a ComicResult, owned: &'a Option<Owned>) -> Element<'a, Action> {
    // On the cover, as there is no room beside the facts in a narrow window
    let start = container(download(app, index, comic)).align_right(Fill).align_bottom(Fill).padding(6);
    let content = column![
        stack![cover(app, comic.thumbnail_url.as_deref()), start],
        container(title(&comic.title, 2)).height(38),
        row![facts(comic), space().width(Fill)].push(owned.as_ref().map(badge)).height(20).align_y(Center),
    ];
    button(content.spacing(6)).padding(8).width(Fill).height(Fill).style(theme::card).on_press(Action::Open(index)).into()
}

/// A comic in the list
fn line<'a>(app: &App, index: usize, comic: &'a ComicResult, owned: &'a Option<Owned>) -> Element<'a, Action> {
    let number = text(index + 1).size(12).style(theme::muted).width(32);
    let start = download(app, index, comic);
    let content = row![number, title(&comic.title, 1)].push(owned.as_ref().map(badge)).push(facts(comic)).push(start);
    let content = content.spacing(12).height(LINE).align_y(Center);
    button(content).padding([6, 12]).width(Fill).style(theme::card).on_press(Action::Open(index)).into()
}

/// Queues the comic, and then shows how far it is and cancels or resumes it, or asks which books. It is
/// within the button that opens the comic, and keeps the clicks from that.
fn download<'a>(app: &App, index: usize, comic: &ComicResult) -> Element<'a, Action> {
    let start = |label| button(text(label).size(12).center().width(Fill)).padding([4, 0]).width(START);
    let tasks: Vec<_> = app.unfinished_of(&comic.page_url).collect();
    let Some(first) = first(&tasks) else {
        return opaque(start("Download".into()).style(theme::secondary).on_press(Action::Queue(index)));
    };
    let (label, part) = on_button(first, &tasks);
    let start = start(label).style(theme::filled_to(part, first.is_paused()));
    if first.is_choosing() {
        return opaque(start.on_press(Action::ChooseBooks(first.id)));
    }
    let (hint, action) = on_click(first);
    let hint = container(text(hint).size(12)).padding(8).style(theme::elevated);
    opaque(tooltip(start.on_press(action), hint, tooltip::Position::Top))
}

/// What a click on the button does while it is about this download, and how its tooltip says so
pub fn on_click(first: &DownloadTask) -> (&'static str, Action) {
    match first.is_paused() {
        true => ("Click to resume", Action::ResumePage(first.url.clone())),
        false => ("Click to cancel", Action::CancelPage(first.url.clone())),
    }
}

/// The one of these downloads that the button is about: what runs goes before what waits
fn first<'a>(tasks: &[&'a DownloadTask]) -> Option<&'a DownloadTask> {
    use DownloadStatus::{Choosing, Downloading, Extracting, Paused, Pending};
    [Downloading, Extracting, Choosing, Pending, Paused].into_iter().find_map(|s| tasks.iter().copied().find(|t| t.status == s))
}

/// What the button of a comic says while these downloads of its page are not over, and the part
/// of it that is filled, if that is known. Books that download at once count as one, and so do
/// paused ones.
fn on_button(first: &DownloadTask, tasks: &[&DownloadTask]) -> (String, Option<f32>) {
    use DownloadStatus::{Downloading, Extracting, Paused};
    let known = tasks.iter().filter(|t| t.status == first.status && t.total_bytes > 0);
    let (done, total) = known
        .fold((0.0, 0.0), |(done, total), t| (done + t.bytes_downloaded.min(t.total_bytes) as f64, total + t.total_bytes as f64));
    let part = match first.status {
        // Rounded down, so that 100% is all of it
        Downloading if total > 0.0 => return (format!("{}%", (done * 100.0 / total) as u8), Some((done / total) as f32)),
        Downloading => None,
        Paused if total > 0.0 => Some((done / total) as f32),
        Extracting => Some(1.0),
        _ => Some(0.0),
    };
    (progress(first).to_string(), part)
}

/// How far a download that is not over yet is, in a word or two
pub fn progress(task: &DownloadTask) -> &'static str {
    match task.status {
        DownloadStatus::Pending => "Queued",
        DownloadStatus::Paused => "Paused",
        DownloadStatus::Choosing => "Choose books",
        DownloadStatus::Extracting => "Processing",
        _ => "Downloading",
    }
}

/// Stands for a [`card`] on its way, in the same places
fn waiting_card<'a>() -> Element<'a, Action> {
    let content = column![
        container(space()).width(Fill).height(Fill).style(theme::skeleton),
        container(waiting_text(8, TITLE_LINE)).height(38),
        waiting_text(5, 20.0),
    ];
    container(content.spacing(6)).padding(8).width(Fill).height(Fill).style(theme::panel).into()
}

/// Stands for a [`line`] on its way
fn waiting_line<'a>() -> Element<'a, Action> {
    let content =
        row![waiting_text(6, TITLE_LINE).width(32), waiting_text(5, TITLE_LINE), waiting_text(9, TITLE_LINE).width(110)];
    container(content.spacing(12).height(LINE).align_y(Center)).padding([6, 12]).width(Fill).style(theme::panel).into()
}

/// A bar in place of a line of text that is `height` high, over so many tenths of the width
pub fn waiting_text<'a>(tenths: u16, height: f32) -> Row<'a, Action> {
    let bar = container(space()).width(FillPortion(tenths)).height(height * 0.6).style(theme::skeleton);
    row![bar, space().width(FillPortion(10 - tenths))].height(height).align_y(Center)
}

/// The cover at `url` as a whole in the space there is, or a placeholder for it
pub fn cover<'a>(app: &'a App, url: Option<&str>) -> Element<'a, Action> {
    match url.map(|url| app.cover(url)) {
        Some(Some(Cover::Ready(handle))) => {
            image(handle).content_fit(ContentFit::Contain).border_radius(6).width(Fill).height(Fill).into()
        }
        // On its way, or to be loaded once it is near the screen
        Some(Some(Cover::Loading { .. }) | None) => container(space()).width(Fill).height(Fill).style(theme::skeleton).into(),
        Some(Some(Cover::Failed)) | None => container(text("No cover").size(12)).center(Fill).style(theme::placeholder).into(),
    }
}

pub fn badge(owned: &Owned) -> Element<'_, Action> {
    let (label, style): (_, fn(&Theme) -> container::Style) = match owned.source {
        Source::Komga => ("Komga", theme::komga_badge),
        Source::Local => ("Local", theme::local_badge),
    };
    let badge = container(text(label).size(11)).padding([1, 6]).style(style);
    let reason = container(text(&owned.reason).size(12)).padding(8).max_width(320).style(theme::elevated);
    tooltip(badge, reason, tooltip::Position::Top).into()
}

/// What is shown, and the buttons to turn pages
fn status(browse: &Browse) -> Element<'_, Action> {
    let scroll = browse.view == ViewMode::Scroll;
    let shown = match &browse.loading {
        Some(load) if load.fresh || scroll => format!("Loading {}...", load.feed.label()),
        Some(load) => format!("Loading {}, page {}...", load.feed.label(), load.page),
        None if browse.page == 0 => String::new(),
        None if scroll => format!("{}, {} comics", browse.feed.label(), browse.comics.len()),
        None => format!("{}, page {}", browse.feed.label(), browse.page),
    };
    let shown = container(text(shown).size(13).style(theme::muted)).center_x(Fill);
    if scroll {
        return shown.padding([6, 20]).style(theme::bar).into();
    }
    let idle = browse.loading.is_none();
    let turn = |label, action, possible: bool| {
        button(text(label).size(14)).padding([6, 16]).style(theme::secondary).on_press_maybe((idle && possible).then_some(action))
    };
    let bar =
        row![turn("Prev", Action::PreviousPage, browse.page > 1), shown, turn("Next", Action::NextPage, browse.has_next()),];
    container(bar.align_y(Center)).padding([10, 20]).style(theme::bar).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_are_loaded_around_the_screen() {
        // 100 comics, 10 pixels each, in a window of 100
        assert_eq!(near(0.0, 100.0, 1000.0, 100), 0..20);
        assert_eq!(near(500.0, 100.0, 1000.0, 100), 40..70);
        assert_eq!(near(900.0, 100.0, 1000.0, 100), 80..100);
        // Nothing there, or a layout that is out of date
        assert_eq!(near(0.0, 100.0, 0.0, 0), 0..0);
        assert_eq!(near(900.0, 100.0, 100.0, 5), 5..5);
    }

    #[test]
    fn the_button_shows_how_far_the_downloads_of_a_page_are() {
        use DownloadStatus::{Choosing, Completed, Downloading, Extracting, Paused, Pending};
        let says = |tasks: &[(DownloadStatus, u64, u64)]| {
            let task = |(status, done, total): &(DownloadStatus, u64, u64)| {
                let mut task = DownloadTask::new(1, "Saga".into(), "https://page/".into());
                (task.status, task.bytes_downloaded, task.total_bytes) = (status.clone(), *done, *total);
                task
            };
            let tasks: Vec<_> = tasks.iter().map(task).collect();
            let tasks: Vec<_> = tasks.iter().collect();
            first(&tasks).map(|first| on_button(first, &tasks))
        };
        let some = |label: &str, part| Some((label.to_string(), part));
        assert_eq!(says(&[]), None);
        assert_eq!(says(&[(Completed, 5, 5)]), None);
        // One that goes on later has bytes already
        assert_eq!(says(&[(Pending, 3, 8)]), some("Queued", Some(0.0)));
        assert_eq!(says(&[(Choosing, 0, 0)]), some("Choose books", Some(0.0)));
        assert_eq!(says(&[(Extracting, 8, 8)]), some("Processing", Some(1.0)));

        assert_eq!(says(&[(Downloading, 0, 8)]), some("0%", Some(0.0)));
        assert_eq!(says(&[(Downloading, 2, 8)]), some("25%", Some(0.25)));
        assert_eq!(says(&[(Downloading, 1999, 2000)]), some("99%", Some(0.9995)));
        assert_eq!(says(&[(Downloading, 8, 8)]), some("100%", Some(1.0)));
        // More than was announced, or nothing was
        assert_eq!(says(&[(Downloading, 9, 8)]), some("100%", Some(1.0)));
        assert_eq!(says(&[(Downloading, 5, 0)]), some("Downloading", None));
        assert_eq!(says(&[(Downloading, u64::MAX, u64::MAX), (Downloading, 1, 1)]), some("100%", Some(1.0)));

        // Books of one page: those that download count together, each up to its own size
        assert_eq!(says(&[(Downloading, 1, 2), (Downloading, 1, 6)]), some("25%", Some(0.25)));
        assert_eq!(says(&[(Downloading, 9, 2), (Downloading, 0, 2)]), some("50%", Some(0.5)));
        assert_eq!(says(&[(Downloading, 5, 0), (Downloading, 1, 4)]), some("25%", Some(0.25)));
        // In any order, what runs goes first
        assert_eq!(says(&[(Pending, 0, 0), (Extracting, 9, 9), (Downloading, 1, 4)]), some("25%", Some(0.25)));
        assert_eq!(says(&[(Pending, 0, 0), (Choosing, 0, 0), (Extracting, 9, 9)]), some("Processing", Some(1.0)));
        assert_eq!(says(&[(Pending, 0, 0), (Choosing, 0, 0)]), some("Choose books", Some(0.0)));

        // A paused one keeps its fill, if its size is known, and goes last
        assert_eq!(says(&[(Paused, 2, 8)]), some("Paused", Some(0.25)));
        assert_eq!(says(&[(Paused, 5, 0)]), some("Paused", Some(0.0)));
        assert_eq!(says(&[(Paused, 1, 2), (Paused, 1, 6), (Completed, 5, 5)]), some("Paused", Some(0.25)));
        assert_eq!(says(&[(Paused, 2, 8), (Pending, 0, 0)]), some("Queued", Some(0.0)));
        assert_eq!(says(&[(Paused, 2, 8), (Choosing, 0, 0)]), some("Choose books", Some(0.0)));
        assert_eq!(says(&[(Paused, 2, 8), (Extracting, 9, 9)]), some("Processing", Some(1.0)));
        assert_eq!(says(&[(Paused, 8, 8), (Downloading, 1, 4)]), some("25%", Some(0.25)));
    }
}
