//! The Browse view: feeds, search, filters and the results, as a list, pages of
//! covers, or one grid that grows as it is scrolled.

use super::detail;
use super::downloads;
use super::marquee::{Drag, Marquee};
use super::menu::Menu;
use super::state::{Action, App, Cover, Message, View};
use super::theme;
use super::title::title;
use crate::config::{AppConfig, ViewMode};
use crate::download::{DownloadStatus, DownloadTask};
use crate::filter;
use crate::ownership::{Owned, Source};
use crate::scraper::{self, Batch, ComicResult, FeedSource};
use crate::sort::SortBy;
use anyhow::Result;
use iced::keyboard::Modifiers;
use iced::widget::{
    Container, Row, button, center, checkbox, column, container, grid, hover, image, opaque, operation, pick_list, progress_bar,
    responsive, row, scrollable, sensor, space, stack, text, text_input, tooltip,
};
use iced::{Center, ContentFit, Element, Fill, FillPortion, Padding, Size, Task, Theme, padding, task};
use std::cell::Cell;
use std::collections::HashSet;
use std::fmt::{self, Display};
use std::ops::Range;
use std::time::{Duration, Instant};

/// Comics on a page of the grid if its limits do not say, also the least that scrolling adds
const GRID_PAGE: usize = 12;
/// Comics on a page of the list
const LIST_PAGE: usize = 24;
const RESULTS: &str = "results";
pub const SEARCH: &str = "search";
/// How far below the window the end may be, in pixels, when more is loaded
const NEAR_END: f32 = 500.0;
/// Below this width the search gets a row of its own
const NARROW: f32 = 960.0;
/// How high the list of the downloads is at most
const ACTIVITY: f32 = 240.0;
/// How high a line of a title is
const TITLE_LINE: f32 = 18.2;
/// How high the content of a line of the list is, which its button needs
const LINE: f32 = 24.0;
/// The space below a line of the list, with or without a progress bar in it
const BELOW_LINE: f32 = 6.0;
/// Around a line of the list and the space below it
const LINE_PADDING: Padding = Padding { top: 6.0, right: 12.0, bottom: 0.0, left: 12.0 };
/// How wide the status of a download is in the list, whatever it says, so that nothing moves as that changes
const STATUS: f32 = 96.0;
/// The least width of a card, the space between two, and that beside all of them
const CARD: f32 = 180.0;
const GAP: f32 = theme::M;
const SIDE: f32 = theme::XL;
/// The part of a card that is no cover: beside it, and below it with the title and the facts
const FRAME: f32 = 16.0;
const FOOTER: f32 = 90.0;
/// How wide the space for a cover is, in parts of its height
const COVER: f32 = 0.67;
/// The space between two lines of the list
const LINE_GAP: f32 = 4.0;
/// The space above and below all of them, and how high the end of the scrolled results is
const EDGE: f32 = 4.0;
const MORE: f32 = 56.0;
/// How wide the open comic is. It is beside the results if two cards fit there, or else over them.
pub const INSPECTOR: f32 = 340.0;
const BESIDE: f32 = INSPECTOR + 2.0 * (CARD + SIDE) + GAP;
/// A second click within this time belongs to the first, and must not press what that one brought up
pub const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// The earliest year, and the lowest and highest issue
type Filters = [Option<u32>; 3];

/// How many cards are to be on screen, as far as that is limited
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub columns: Option<usize>,
    pub rows: Option<usize>,
}

impl Limits {
    pub fn of(config: &AppConfig) -> Self {
        Self { columns: config.grid_max_columns, rows: config.grid_visible_rows }
    }
}

/// How the cards are laid out
#[derive(Debug, PartialEq)]
struct Tiles {
    columns: usize,
    /// Of each card, in whole pixels
    width: f32,
    height: f32,
}

impl Tiles {
    /// For results of this size. The cards are as wide as the columns let them be, unless they are
    /// then too high for as many rows as asked for. They are never narrower than [`CARD`] for that.
    /// Without a limit there are as many columns as such cards have room for.
    fn new(size: Size, limits: Limits) -> Self {
        let gaps = |n: usize| (n - 1) as f32 * GAP;
        let fitting = limits.rows.map(|rows| {
            let height = (size.height - 2.0 * EDGE - gaps(rows)) / rows as f32;
            ((height - FOOTER) * COVER + FRAME).max(CARD)
        });
        let columns = match limits.columns {
            Some(most) => columns(size.width, CARD).min(most),
            None => columns(size.width, fitting.unwrap_or(CARD)),
        };
        let width = (size.width - 2.0 * SIDE - gaps(columns)) / columns as f32;
        let width = width.min(fitting.unwrap_or(f32::INFINITY));
        let width = width.floor().max(FRAME + 1.0);
        Self { columns, width, height: ((width - FRAME) / COVER + FOOTER).floor() }
    }

    /// The space beside all of them, which are in the middle
    fn side(&self, width: f32) -> f32 {
        ((width - self.columns as f32 * (self.width + GAP) + GAP) / 2.0).max(0.0)
    }
}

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

/// The comics that are selected, by the addresses of their pages
#[derive(Default)]
pub struct Selection {
    urls: HashSet<String>,
    /// The comic that Shift+click selects a range from
    anchor: Option<String>,
    drag: Option<Dragged>,
}

/// A box that is being drawn
struct Dragged {
    /// The comics that were selected before
    before: HashSet<String>,
    /// Those that were held when it started
    modifiers: Modifiers,
}

impl Selection {
    pub fn len(&self) -> usize {
        self.urls.len()
    }

    pub fn has(&self, comic: &ComicResult) -> bool {
        self.urls.contains(&comic.page_url)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn select_all(&mut self, comics: &[ComicResult]) {
        self.urls = comics.iter().map(|c| c.page_url.clone()).collect();
    }

    /// A right click on the one of `comics` at `index`, which leaves a selection that it is part of
    pub fn point(&mut self, comics: &[ComicResult], index: usize) {
        if let Some(comic) = comics.get(index).filter(|c| !self.has(c)) {
            self.urls = HashSet::from([comic.page_url.clone()]);
            self.anchor = Some(comic.page_url.clone());
        }
    }

    /// Select what is in a box: only that, with Shift that too, or with Ctrl the other way around
    /// than before
    fn drag(&mut self, comics: &[ComicResult], drag: Drag, modifiers: Modifiers) {
        if drag == Drag::Start {
            self.drag = Some(Dragged { before: self.urls.clone(), modifiers });
        }
        // Not if the comics it started on are gone
        let Some(Dragged { before, modifiers }) = &self.drag else { return };
        let (adds, toggles) = (modifiers.shift(), modifiers.command() && !modifiers.shift());
        let over = match drag {
            Drag::Start => Vec::new(),
            Drag::Over(over) => over,
            Drag::End(near) => {
                let near = near.and_then(|index| comics.get(index)).map(|c| c.page_url.clone());
                if near.is_some() || !(adds || toggles) {
                    self.anchor = near;
                }
                self.drag = None;
                return;
            }
            Drag::Cancel => {
                self.urls = self.drag.take().map(|d| d.before).unwrap_or_default();
                return;
            }
        };
        let over: HashSet<String> = over.into_iter().filter_map(|index| comics.get(index)).map(|c| c.page_url.clone()).collect();
        self.urls = match (adds, toggles) {
            (true, _) => before | &over,
            (_, true) => before ^ &over,
            _ => over,
        };
    }

    /// A click on the one of `comics` at `index`. Returns whether it is a plain one, which opens the
    /// comic and leaves the selection as it is.
    fn click(&mut self, comics: &[ComicResult], index: usize, modifiers: Modifiers) -> bool {
        let Some(comic) = comics.get(index) else { return false };
        let url = &comic.page_url;
        let anchor = self.anchor.as_ref().filter(|_| modifiers.shift());
        if let Some(from) = anchor.and_then(|anchor| comics.iter().position(|c| c.page_url == *anchor)) {
            self.urls = comics[from.min(index)..=from.max(index)].iter().map(|c| c.page_url.clone()).collect();
            return false;
        }
        self.anchor = Some(url.clone());
        if modifiers.command() {
            if !self.urls.remove(url) {
                self.urls.insert(url.clone());
            }
        } else if modifiers.shift() {
            self.urls = HashSet::from([url.clone()]);
        }
        !modifiers.command() && !modifiers.shift()
    }
}

pub struct Browse {
    pub view: ViewMode,
    limits: Limits,
    /// The feed that is shown, with which filters
    feed: FeedSource,
    filters: Filters,
    /// All that was fetched of the feed, as the site lists it
    fetched: Vec<ComicResult>,
    pub sort: SortBy,
    /// The same as `sort` says. Pages are parts of it, so turning back needs no request.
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
    /// How far down the results are scrolled, in pixels. The view notes it in every frame, as a message
    /// for that would build all of it anew.
    offset: Cell<f32>,
    /// The first comic on screen
    top: usize,
    /// The comics on screen and around it, whose covers are loaded
    near: Range<usize>,
    pub query: String,
    /// The text of the filters
    pub typed: [String; 3],
    pub filters_open: bool,
    /// Only of `comics`
    pub selection: Selection,
    /// When a dialog over the results, or the comic beside them, was last closed
    pub uncovered: Option<Instant>,
    /// When a click last opened the comic beside the results, which moves them
    pub opened: Option<Instant>,
    /// How many comics were beside each other, and how far a row was below the one above it, when that was last known
    laid_out: Option<(usize, f32)>,
    pub menu: Option<Menu>,
    /// Set for a while after a link was copied
    pub copied: Option<u64>,
}

impl Browse {
    pub fn new(config: &AppConfig) -> Self {
        Self {
            view: config.view,
            limits: Limits::of(config),
            feed: FeedSource::Latest,
            filters: Filters::default(),
            fetched: Vec::new(),
            sort: SortBy::default(),
            comics: Vec::new(),
            owned: Vec::new(),
            next: 1,
            end: false,
            page: 0,
            grown: 0,
            loading: None,
            offset: Cell::new(0.0),
            top: 0,
            near: 0..0,
            query: String::new(),
            typed: Self::saved_filters(config),
            filters_open: false,
            selection: Selection::default(),
            uncovered: None,
            opened: None,
            laid_out: None,
            menu: None,
            copied: None,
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

    /// The comic that is selected, if it is the only one
    pub fn only_selected(&self) -> Option<usize> {
        if self.selection.len() != 1 {
            return None;
        }
        self.comics.iter().position(|c| self.selection.has(c))
    }

    /// Select the comics of this page, or all of them if they scroll. While only placeholders
    /// are drawn, the selection stays as it is.
    pub fn select_all(&mut self) {
        let (shown, _) = self.drawn();
        if !shown.is_empty() {
            self.selection.select_all(&self.comics[shown]);
        }
    }

    /// How far down to show the results, `height` of all their `content`, now that they are `laid_out`
    /// like this: the comic that was last clicked stays where it is on screen, or else the top one.
    /// None if nothing moved.
    fn reflowed(&self, height: f32, content: f32, laid_out: (usize, f32)) -> Option<f32> {
        let old = self.laid_out.filter(|old| *old != laid_out)?;
        let ((shown, _), offset) = (self.drawn(), self.offset.get());
        let row =
            |index: usize, (columns, pitch): (usize, f32)| EDGE + (index.saturating_sub(shown.start) / columns) as f32 * pitch;
        let clicked = self.selection.anchor.as_ref().and_then(|url| self.comics.iter().position(|c| c.page_url == *url));
        let on_screen = |index: &usize| {
            let middle = row(*index, old) + (old.1 - GAP) / 2.0;
            shown.contains(index) && (offset..offset + height).contains(&middle)
        };
        let index = clicked.filter(on_screen).unwrap_or(self.top);
        let most = (content - height).max(0.0);
        Some((row(index, laid_out) - row(index, old) + offset).clamp(0.0, most))
    }

    /// The feed on its way, or else the one shown
    fn target(&self) -> &FeedSource {
        self.loading.as_ref().map_or(&self.feed, |l| &l.feed)
    }

    fn is_search(&self) -> bool {
        matches!(self.target(), FeedSource::Search(_))
    }

    /// How many filters the comics shown, or on their way, had to pass
    fn filter_count(&self) -> usize {
        self.loading.as_ref().map_or(&self.filters, |l| &l.filters).iter().flatten().count()
    }

    fn page_size(&self) -> usize {
        match (self.view, self.limits) {
            (ViewMode::List, _) => LIST_PAGE,
            // Not as many columns as there are now, as pages would change with the window
            (ViewMode::Grid, Limits { columns: Some(columns), rows: Some(rows) }) => columns * rows,
            _ => GRID_PAGE,
        }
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
        self.offset.set(0.0);
        self.near = self.shown();
        self.top = self.near.start;
        self.scroll_back()
    }

    /// Scroll to where the results were, such as after another view was up
    pub fn scroll_back(&self) -> Task<Message> {
        operation::scroll_to(RESULTS, scrollable::AbsoluteOffset { x: 0.0, y: self.offset.get() })
    }

    /// The first comic on screen, and those on it and around it, in results that show from `y` on
    fn place(&self, y: f32, height: f32, content: f32, columns: usize) -> (usize, Range<usize>) {
        let (shown, waiting) = self.drawn();
        let near = |height| {
            let near = near(y, height, content, shown.len() + waiting, columns);
            (shown.start + near.start).min(shown.end)..(shown.start + near.end).min(shown.end)
        };
        (near(0.0).start, near(height))
    }

    /// Note where the results are in this frame. Returns whether that takes an [`Action::Scrolled`]:
    /// if other comics are on screen, or they are laid out in another way.
    fn passes(&self, y: f32, height: f32, content: f32, laid_out: (usize, f32)) -> bool {
        if self.drawn().0.is_empty() {
            return false;
        }
        if self.laid_out != Some(laid_out) {
            // Where they were before is still needed
            return true;
        }
        self.offset.set(y);
        self.place(y, height, content, laid_out.0) != (self.top, self.near.clone())
    }

    /// The covers to have in memory
    pub fn covers(&self) -> impl Iterator<Item = &str> {
        let near = if self.view == ViewMode::List { 0..0 } else { self.near.clone() };
        self.comics.get(near).unwrap_or_default().iter().filter_map(|c| c.thumbnail_url.as_deref())
    }
}

/// How many cards that are at least this wide are beside each other in this width
fn columns(width: f32, card: f32) -> usize {
    (((width - 2.0 * SIDE + GAP) / (card + GAP)) as usize).max(1)
}

/// Which of `len` comics in rows of one height are on screen, or up to a screen away, in whole rows.
/// The results are `content` high, and `height` of that shows from `y` on.
fn near(y: f32, height: f32, content: f32, len: usize, columns: usize) -> Range<usize> {
    let at = |y: f32| y.max(0.0) / content.max(1.0) * len as f32;
    let end = (at(y + 2.0 * height).ceil() as usize).next_multiple_of(columns).min(len);
    (at(y - height) as usize / columns * columns).min(end)..end
}

impl App {
    /// A click on the comic at `index`, with the modifiers that are held
    pub fn click_comic(&mut self, index: usize) -> Task<Message> {
        let browse = &mut self.browse;
        if !browse.selection.click(&browse.comics, index, self.modifiers) {
            return Task::none();
        }
        if self.detail.is_none() {
            self.browse.opened = Some(Instant::now());
        }
        self.open_comic(index)
    }

    /// The box of a comic does what Ctrl+click does, and with Shift selects a range too
    pub fn check_comic(&mut self, index: usize) {
        self.browse.selection.click(&self.browse.comics, index, self.modifiers | Modifiers::COMMAND);
    }

    /// A click between the comics selects none, unless keys are held to keep what is selected
    pub fn click_gap(&mut self) {
        if self.modifiers.is_empty() {
            self.browse.selection.clear();
        }
    }

    pub fn drag(&mut self, drag: Drag) {
        self.browse.selection.drag(&self.browse.comics, drag, self.modifiers);
    }

    pub fn open_feed(&mut self, feed: FeedSource) -> Task<Message> {
        self.view = View::Browse;
        if matches!(feed, FeedSource::Search(_)) != self.browse.is_search() {
            self.reset_sort();
        }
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

    /// Show the comics in this order, from the first page on
    pub fn sort_by(&mut self, sort: SortBy) -> Task<Message> {
        if sort == self.browse.sort {
            return Task::none();
        }
        self.browse.sort = sort;
        self.arrange();
        let browse = &mut self.browse;
        browse.selection.clear();
        if let Some(load) = &mut browse.loading {
            // What is on its way does not turn the page
            load.page = 1;
        }
        // Not the covers of all that was scrolled through
        let near = browse.near.len().max(2 * GRID_PAGE);
        let top = browse.show_page(browse.page.min(1));
        browse.near.end = browse.near.end.min(near);
        Task::batch([top, self.load_covers()])
    }

    /// Back to the order of the site. The caller loads the feed anew.
    pub fn reset_sort(&mut self) {
        self.browse.sort = SortBy::default();
        self.arrange();
    }

    /// Put what was fetched in order, always from that of the site, so that equal ones keep it
    fn arrange(&mut self) {
        let browse = &mut self.browse;
        browse.comics = browse.fetched.clone();
        browse.sort.sort(&mut browse.comics);
        self.mark_owned();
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
        self.divide()
    }

    /// Lay the cards out within the limits of the settings, saved or not
    pub fn limit_grid(&mut self) -> Task<Message> {
        let (limits, page) = (self.settings.limits(), self.browse.page_size());
        self.browse.limits = limits;
        if self.browse.page_size() == page {
            return Task::none();
        }
        // Where the comics were on another page says nothing
        self.browse.laid_out = None;
        self.divide()
    }

    /// Pages have another size, or are no longer there
    fn divide(&mut self) -> Task<Message> {
        let view = self.browse.view;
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
        // From then on it stays there as more is added below, and not that far down in relation to all
        let there = there.chain(operation::scroll_by(RESULTS, scrollable::AbsoluteOffset { x: 0.0, y: 0.0 }));
        Task::batch([there, self.load_covers()])
    }

    /// The results show from `y` on, `height` of all their `content`
    pub fn scrolled(&mut self, y: f32, height: f32, content: f32, laid_out: (usize, f32)) -> Task<Message> {
        let browse = &mut self.browse;
        if browse.drawn().0.is_empty() {
            // Only placeholders, or nothing: the comics come back to where they were
            return Task::none();
        }
        let moved = browse.reflowed(height, content, laid_out);
        browse.laid_out = Some(laid_out);
        let y = moved.unwrap_or(y);
        browse.offset.set(y);
        let there = if moved.is_some() { browse.scroll_back() } else { Task::none() };
        let (top, near) = browse.place(y, height, content, laid_out.0);
        browse.top = top;
        if near == browse.near {
            return there;
        }
        browse.near = near;
        Task::batch([there, self.load_covers()])
    }

    /// Fetch comics until `page` is whole, instead of what is on its way. If `fresh`,
    /// from the start of the feed, or else from where the last ones ended.
    fn fetch_feed(&mut self, feed: FeedSource, filters: Filters, fresh: bool, page: usize) -> Task<Message> {
        let id = self.next_id();
        if fresh {
            self.browse.selection.clear();
            // Its comic is about to be replaced
            self.browse.menu = None;
        }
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
                // They may be in another order than before
                return Task::batch([self.browse.scroll_back(), self.load_covers()]);
            }
        };
        let browse = &mut self.browse;
        if !batch.comics.is_empty() {
            browse.grown = id;
            if browse.sort != SortBy::Default {
                // The index it has may now be that of another comic
                browse.menu = None;
            }
        }
        (browse.next, browse.end) = (batch.next, batch.end);
        if load.fresh {
            (browse.feed, browse.filters, browse.fetched) = (load.feed, load.filters, batch.comics);
        } else {
            browse.fetched.extend(batch.comics);
        }
        self.arrange();
        let browse = &mut self.browse;
        let scroll = if load.fresh {
            browse.show_page(1)
        } else if load.page != browse.page {
            browse.show_page(load.page)
        } else {
            // The new ones are right below the window, or among the others if those are sorted
            browse.near.end = browse.shown().end;
            Task::none()
        };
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
        let finished = self.downloads.iter().filter(|t| t.is_finished());
        self.dashboard.shelved = finished.filter_map(|t| Some((t.id, self.in_komga(&t.title)?.reason))).collect();
        let open = self.detail.as_ref().map(|d| self.owned(&d.comic.title, &d.comic.page_url));
        if let (Some(detail), Some(owned)) = (&mut self.detail, open) {
            detail.owned = owned;
        }
    }
}

pub fn view(app: &App) -> Element<'_, Action> {
    responsive(|size| {
        let narrow = size.width < NARROW;
        let beside = if app.detail.is_some() && size.width >= BESIDE { INSPECTOR } else { 0.0 };
        // Without the bars, whose height differs
        let results = responsive(|size| results(app, size));
        let results = container(results).padding(padding::right(beside)).height(Fill);
        // On top in any case, so that the results keep their place in the tree, and so how far they are scrolled
        let inspector = app.detail.as_ref().map(|detail| container(opaque(detail::inspector(app, detail))).align_right(Fill));
        let inspector = inspector.map(|inspector| inspector.width(Fill).height(Fill));
        let results = stack![results].push(inspector);
        // Always there, so that what follows keeps its place
        let activity = container(app.activity.then(|| downloads::activity(app, (size.height * 0.4).min(ACTIVITY))));
        column![controls(&app.browse, narrow), results, activity, status(app, narrow)].into()
    })
    .into()
}

fn controls(browse: &Browse, narrow: bool) -> Element<'_, Action> {
    let feeds = FeedSource::TABS.iter().map(|feed| {
        let style = theme::tab(browse.target() == feed);
        button(text(feed.label()).size(theme::BODY))
            .padding(theme::CONTROL)
            .style(style)
            .on_press(Action::Feed(feed.clone()))
            .into()
    });
    let search = text_input("Search", &browse.query)
        .id(SEARCH)
        .on_input(Action::Query)
        .on_submit(Action::Search)
        .style(theme::input)
        .padding(theme::CONTROL)
        .size(theme::BODY);
    let count = browse.filter_count();
    let label = if count > 0 { format!("Filters ({count})") } else { "Filters".to_string() };
    let toggle = button(text(label).size(theme::BODY))
        .padding(theme::CONTROL)
        .style(theme::toggle(browse.filters_open, count > 0 || browse.sort != SortBy::Default))
        .on_press(Action::ToggleFilters);
    let views = [("Scroll", ViewMode::Scroll), ("Grid", ViewMode::Grid), ("List", ViewMode::List)].map(|(label, view)| {
        let style = theme::nav(browse.view == view);
        button(text(label).size(theme::LABEL)).padding(theme::SEGMENT).style(style).on_press(Action::ViewAs(view)).into()
    });
    let (feeds, views) =
        (row(feeds).spacing(theme::XS), container(row(views).spacing(theme::XXS)).padding(theme::XXS).style(theme::group));
    let mut controls = match narrow {
        false => column![row![feeds, search, toggle, views].spacing(theme::M).align_y(Center)],
        true => {
            column![
                row![feeds, space().width(Fill), views].align_y(Center),
                row![search, toggle].spacing(theme::M).align_y(Center)
            ]
        }
    };
    if browse.filters_open {
        controls = controls.push(filters(browse));
    }
    controls.spacing(theme::S).padding([theme::M, theme::XL]).into()
}

/// An order as the list of them names it
#[derive(Clone, PartialEq)]
struct Order {
    sort: SortBy,
    search: bool,
}

impl Display for Order {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self.sort {
            SortBy::Default if self.search => "Relevance",
            SortBy::Default => "Default",
            SortBy::YearNewest => "Newest year",
            SortBy::YearOldest => "Oldest year",
            SortBy::SizeLargest => "Largest size",
            SortBy::SizeSmallest => "Smallest size",
        })
    }
}

fn filters(browse: &Browse) -> Element<'_, Action> {
    let filter = |index: usize, label: &'static str| {
        let input = text_input("Any", &browse.typed[index])
            .on_input(move |value| Action::Filter(index, value))
            .on_submit(Action::ApplyFilters)
            .style(theme::input)
            .padding(theme::CONTROL)
            .size(theme::LABEL)
            .width(80);
        row![text(label).size(theme::LABEL).style(theme::muted), input].spacing(theme::S).align_y(Center)
    };
    let small =
        |label, action| button(text(label).size(theme::LABEL)).padding(theme::CONTROL).style(theme::secondary).on_press(action);
    let order = |sort| Order { sort, search: browse.is_search() };
    let orders = pick_list(SortBy::ALL.map(order), Some(order(browse.sort)), |order| Action::Sort(order.sort))
        .style(theme::picker)
        .menu_style(theme::picker_menu)
        .padding(theme::CONTROL)
        .text_size(theme::LABEL)
        .width(140);
    row![
        filter(0, "From year"),
        filter(1, "Issue from"),
        filter(2, "Issue to"),
        small("Apply", Action::ApplyFilters),
        small("Clear", Action::ClearFilters),
        row![text("Sort by").size(theme::LABEL).style(theme::muted), orders].spacing(theme::S).align_y(Center),
    ]
    .spacing(theme::S)
    .align_y(Center)
    // Below the filters where there is no room beside them
    .wrap()
    .into()
}

/// In place of a list that has nothing: what that means, and what to do about it
pub fn empty<'a>(what: impl text::IntoFragment<'a>, hint: &'a str, act: Option<(&'a str, Action)>) -> Element<'a, Action> {
    let act = act.map(|(label, action)| {
        button(text(label).size(theme::LABEL)).padding(theme::CONTROL).style(theme::secondary).on_press(action)
    });
    let note = column![text(what).size(theme::BODY), text(hint).size(theme::LABEL).style(theme::muted)]
        .spacing(theme::XS)
        .align_x(Center);
    center(column![note].push(act).spacing(theme::M).align_x(Center)).into()
}

/// The results in this space
fn results(app: &App, size: Size) -> Element<'_, Action> {
    let browse = &app.browse;
    let (shown, waiting) = browse.drawn();
    if browse.comics.is_empty() && waiting == 0 {
        let filtered = browse.filter_count() > 0;
        return match (browse.page, browse.end) {
            (0, _) => {
                let retry = ("Try again", Action::Feed(browse.feed.clone()));
                empty("No comics loaded", "getcomics.org may be down, or this computer offline.", Some(retry))
            }
            (_, true) => {
                let what = match &browse.feed {
                    FeedSource::Search(query) => format!("No comics found for \"{query}\""),
                    feed => format!("No comics found in {}", feed.label()),
                };
                let hint = if filtered { "The filters may leave them out." } else { "Try fewer or other words." };
                empty(what, hint, filtered.then_some(("Clear filters", Action::ClearFilters)))
            }
            (_, false) => {
                empty("No comics match so far", "Older ones may pass the filters.", Some(("Look further", Action::NextPage)))
            }
        };
    }
    let comics = browse.comics.iter().zip(&browse.owned).enumerate().skip(shown.start).take(shown.len());
    let tiles = Tiles::new(size, browse.limits);
    let ((columns, pitch), side) = match browse.view {
        ViewMode::List => ((1, LINE_PADDING.top + LINE + BELOW_LINE + LINE_GAP), SIDE),
        _ => ((tiles.columns, tiles.height + GAP), tiles.side(size.width)),
    };
    let mut content = match browse.view {
        ViewMode::List => {
            let lines = comics.map(|(index, (comic, owned))| line(app, index, comic, owned));
            column![column(lines.chain((0..waiting).map(|_| waiting_line()))).spacing(LINE_GAP)]
        }
        _ => {
            let cards = comics.map(|(index, (comic, owned))| card(app, index, comic, owned));
            let cards = cards.chain((0..waiting).map(|_| waiting_card()));
            column![grid(cards).columns(columns).spacing(GAP).height(grid::aspect_ratio(tiles.width, tiles.height))]
        }
    };
    if browse.view == ViewMode::Scroll && waiting == 0 {
        content = content.push(more(browse));
    }
    let content = Marquee::new(content.padding([EDGE, side]), shown).on_scroll(move |y, height, content| {
        let passes = browse.passes(y, height, content, (columns, pitch));
        passes.then_some(Action::Scrolled { y, height, content, columns, pitch })
    });
    scrollable(content).id(RESULTS).width(Fill).height(Fill).into()
}

/// The end of the scrolled results, which loads more as it comes near. After an error,
/// or if nothing new matched, that is left to its button.
fn more(browse: &Browse) -> Element<'_, Action> {
    let note = |line| text(line).size(theme::LABEL).style(theme::muted).into();
    let end: Element<'_, Action> = match (&browse.loading, browse.end) {
        (Some(_), _) => note("Loading…"),
        (None, true) => note("That is all"),
        (None, false) => button(text("Load more").size(theme::LABEL)).style(theme::secondary).on_press(Action::NextPage).into(),
    };
    sensor(container(end).center_x(Fill).center_y(MORE))
        .key(browse.grown)
        .anticipate(NEAR_END)
        .on_show(|_| Action::NextPage)
        .into()
}

/// The year and size, as far as they are known
pub fn known(comic: &ComicResult) -> String {
    let facts: Vec<&str> = [&comic.year, &comic.size].into_iter().flatten().map(String::as_str).collect();
    facts.join(" · ")
}

fn facts(comic: &ComicResult, selected: bool) -> Element<'_, Action> {
    text(known(comic)).size(theme::CAPTION).style(theme::on_card(selected)).into()
}

/// Whether this comic is open beside the results
fn is_open(app: &App, comic: &ComicResult) -> bool {
    app.detail.as_ref().is_some_and(|d| d.comic.page_url == comic.page_url)
}

/// A comic with the box to select it, so far from its top and left edge. The box is there while
/// the mouse is over the comic, or while any is selected.
fn with_tick<'a>(
    app: &App,
    index: usize,
    comic: &ComicResult,
    base: Element<'a, Action>,
    padding: [f32; 2],
) -> Element<'a, Action> {
    let tick = checkbox(app.browse.selection.has(comic)).size(20).style(theme::tick).on_toggle(move |_| Action::Check(index));
    let tick = container(tick).padding(padding);
    if app.browse.selection.len() > 0 { stack![base, tick].into() } else { hover(base, tick) }
}

fn card<'a>(app: &'a App, index: usize, comic: &'a ComicResult, owned: &'a Option<Owned>) -> Element<'a, Action> {
    let selected = app.browse.selection.has(comic);
    let mut picture = stack![cover(app, comic.thumbnail_url.as_deref())];
    if let Some(download) = shown_download(app, comic) {
        // On the cover, as there is no room beside the facts in a narrow window
        let label = container(download.label()).align_right(Fill).padding(theme::S);
        picture = picture.push(column![space().height(Fill), label, download.bar(4.0)]);
    }
    let content = column![
        picture,
        container(title(&comic.title, 2)).height(38),
        row![facts(comic, selected), space().width(Fill)].push(owned.as_ref().map(badge)).height(20).align_y(Center),
    ];
    let card = button(content.spacing(theme::S))
        .padding(theme::S)
        .width(Fill)
        .height(Fill)
        .style(theme::card(selected, is_open(app, comic)))
        .on_press(Action::Click(index));
    with_tick(app, index, comic, card.into(), [14.0, 14.0])
}

/// A comic in the list
fn line<'a>(app: &App, index: usize, comic: &'a ComicResult, owned: &'a Option<Owned>) -> Element<'a, Action> {
    let selected = app.browse.selection.has(comic);
    let number = text(index + 1).size(theme::CAPTION).style(theme::on_card(selected)).width(32);
    let download = shown_download(app, comic);
    // Clear of the border below
    let bar = container(download.as_ref().map(|d| d.bar(3.0))).height(BELOW_LINE);
    let label = download.map(|d| d.label().center_x(STATUS));
    let content = row![number, title(&comic.title, 1)].push(label).push(owned.as_ref().map(badge)).push(facts(comic, selected));
    let content = column![content.spacing(theme::M).height(LINE).align_y(Center), bar];
    let style = theme::card(selected, is_open(app, comic));
    let line = button(content).padding(LINE_PADDING).width(Fill).style(style).on_press(Action::Click(index));
    with_tick(app, index, comic, line.into(), [8.0, 12.0])
}

/// How far the downloads of a comic are, as its card or line shows it
#[derive(Debug, PartialEq)]
pub struct Shown {
    label: String,
    /// The part that is done, as far as that is known
    part: f32,
    paused: bool,
}

impl Shown {
    pub fn label<'a>(&self) -> Container<'a, Action> {
        container(text(self.label.clone()).size(theme::CAPTION)).padding(theme::BADGE).style(theme::status_badge(self.paused))
    }

    pub fn bar<'a>(&self, height: f32) -> Element<'a, Action> {
        let style = if self.paused { theme::paused_progress } else { theme::progress };
        progress_bar(0.0..=1.0, self.part).girth(height).style(style).into()
    }
}

/// What there is to show of the downloads of this comic, unless all are over
pub fn shown_download(app: &App, comic: &ComicResult) -> Option<Shown> {
    let tasks: Vec<_> = app.unfinished_of(&comic.page_url).collect();
    first(&tasks).map(|first| summary(first, &tasks))
}

/// The one of these downloads that is shown: what runs goes before what waits
fn first<'a>(tasks: &[&'a DownloadTask]) -> Option<&'a DownloadTask> {
    use DownloadStatus::{Choosing, Downloading, Extracting, Paused, Pending};
    [Downloading, Extracting, Choosing, Pending, Paused].into_iter().find_map(|s| tasks.iter().copied().find(|t| t.status == s))
}

/// What a comic shows while these downloads of its page are not over. Books that download at
/// once count as one, and so do paused ones.
fn summary(first: &DownloadTask, tasks: &[&DownloadTask]) -> Shown {
    use DownloadStatus::{Downloading, Extracting, Paused};
    let known = tasks.iter().filter(|t| t.status == first.status && t.total_bytes > 0);
    let (done, total) = known
        .fold((0.0, 0.0), |(done, total), t| (done + t.bytes_downloaded.min(t.total_bytes) as f64, total + t.total_bytes as f64));
    let part = match first.status {
        Downloading | Paused if total > 0.0 => (done / total) as f32,
        Extracting => 1.0,
        _ => 0.0,
    };
    let label = match first.status {
        // Rounded down, so that 100% is all of it
        Downloading if total > 0.0 => format!("{}%", (done * 100.0 / total) as u8),
        _ => first.status.to_string(),
    };
    Shown { label, part, paused: first.is_paused() }
}

/// Stands for a [`card`] on its way, in the same places
fn waiting_card<'a>() -> Element<'a, Action> {
    let content = column![
        container(space()).width(Fill).height(Fill).style(theme::skeleton),
        container(waiting_text(8, TITLE_LINE)).height(38),
        waiting_text(5, 20.0),
    ];
    container(content.spacing(theme::S)).padding(theme::S).width(Fill).height(Fill).style(theme::panel).into()
}

/// Stands for a [`line`] on its way
fn waiting_line<'a>() -> Element<'a, Action> {
    let content =
        row![waiting_text(6, TITLE_LINE).width(32), waiting_text(5, TITLE_LINE), waiting_text(9, TITLE_LINE).width(110)];
    let content = column![content.spacing(theme::M).height(LINE).align_y(Center), space().height(BELOW_LINE)];
    container(content).padding(LINE_PADDING).width(Fill).style(theme::panel).into()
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
            image(handle).content_fit(ContentFit::Contain).border_radius(theme::RADIUS_SMALL).width(Fill).height(Fill).into()
        }
        // On its way, or to be loaded once it is near the screen
        Some(Some(Cover::Loading { .. }) | None) => container(space()).width(Fill).height(Fill).style(theme::skeleton).into(),
        Some(Some(Cover::Failed)) => {
            container(text("Cover not loaded").size(theme::CAPTION)).center(Fill).style(theme::placeholder).into()
        }
        None => container(text("No cover").size(theme::CAPTION)).center(Fill).style(theme::placeholder).into(),
    }
}

pub fn badge(owned: &Owned) -> Element<'_, Action> {
    let (label, style): (_, fn(&Theme) -> container::Style) = match owned.source {
        Source::Komga => ("Komga", theme::komga_badge),
        Source::Local => ("Local", theme::local_badge),
    };
    let badge = container(text(label).size(theme::CAPTION)).padding(theme::BADGE).style(style);
    let reason = container(text(&owned.reason).size(theme::CAPTION)).padding(theme::S).max_width(320).style(theme::elevated);
    tooltip(badge, reason, tooltip::Position::Top).into()
}

/// The buttons to turn pages, what is shown, what to do with the selected comics, and what the queue
/// does. It is as high with a selection as without, so that the results do not move below the mouse.
fn status(app: &App, narrow: bool) -> Element<'_, Action> {
    let browse = &app.browse;
    let scroll = browse.view == ViewMode::Scroll;
    let mut shown = match &browse.loading {
        Some(load) if load.fresh || scroll => format!("Loading {}…", load.feed.label()),
        Some(load) => format!("Loading {}, page {}…", load.feed.label(), load.page),
        None if browse.page == 0 => String::new(),
        None if scroll => format!("{}, {} comics", browse.feed.label(), browse.comics.len()),
        None => format!("{}, page {}", browse.feed.label(), browse.page),
    };
    let selected = browse.selection.len();
    // Where there is no room for all
    let short = narrow && selected > 0;
    if short {
        shown = String::new();
    }
    if browse.copied.is_some() {
        shown = "Link copied".to_string();
    }
    let shown = text(shown).size(theme::LABEL).wrapping(text::Wrapping::None).style(theme::on_card(selected > 0));
    let shown = container(shown).width(Fill).clip(true);
    let idle = browse.loading.is_none();
    let turn = |label, action, possible: bool| {
        let turn = button(text(label).size(theme::LABEL)).padding(theme::CONTROL).style(theme::secondary);
        (!scroll).then(|| turn.on_press_maybe((idle && possible).then_some(action)))
    };
    let queue =
        button(text(app.queue_status()).size(theme::LABEL)).padding(theme::CONTROL).style(theme::toggle(app.activity, false));
    let queue = queue.on_press(Action::ToggleActivity);
    let bar = row![]
        .push(turn("Previous", Action::PreviousPage, browse.page > 1))
        .push(turn("Next", Action::NextPage, browse.has_next()))
        .push(shown)
        .push((selected > 0).then(|| selection_buttons(app, narrow)))
        .push((!short).then_some(queue));
    column![
        theme::line(),
        container(bar.spacing(theme::M).height(30).align_y(Center))
            .padding([theme::XS, theme::XL])
            .style(theme::dock(selected > 0))
    ]
    .into()
}

/// What can be done with all selected comics
fn selection_buttons(app: &App, narrow: bool) -> Element<'_, Action> {
    let small = |label: String| button(text(label).size(theme::LABEL)).padding(theme::CONTROL).style(theme::secondary);
    let queueable = app.queueable().count();
    let label = match queueable == app.browse.selection.len() {
        true => "Download selected".to_string(),
        // The others are on their way
        false => format!("Download {queueable} of them"),
    };
    let clear = if narrow { "Clear" } else { "Clear selection" };
    let download = small(label).style(theme::primary).on_press_maybe((queueable > 0).then_some(Action::QueueSelected));
    let count = text(format!("{} selected", app.browse.selection.len())).size(theme::LABEL);
    row![count, download].align_y(Center).push(small(clear.into()).on_press(Action::ClearSelection)).spacing(theme::S).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_are_loaded_around_the_screen() {
        // 100 comics, 10 pixels each, in a window of 100
        assert_eq!(near(0.0, 100.0, 1000.0, 100, 1), 0..20);
        assert_eq!(near(500.0, 100.0, 1000.0, 100, 1), 40..70);
        assert_eq!(near(900.0, 100.0, 1000.0, 100, 1), 80..100);
        // Nothing there, or a layout that is out of date
        assert_eq!(near(0.0, 100.0, 0.0, 0, 1), 0..0);
        assert_eq!(near(900.0, 100.0, 100.0, 5, 1), 5..5);
        // Whole rows of six
        assert_eq!(near(500.0, 100.0, 1000.0, 100, 6), 36..72);
        assert_eq!(near(900.0, 100.0, 1000.0, 100, 6), 78..100);
    }

    #[test]
    fn a_comic_shows_how_far_the_downloads_of_a_page_are() {
        use DownloadStatus::{Choosing, Completed, Downloading, Extracting, Paused, Pending};
        let says = |tasks: &[(DownloadStatus, u64, u64)]| {
            let task = |(status, done, total): &(DownloadStatus, u64, u64)| {
                let mut task = DownloadTask::new(1, "Saga".into(), "https://page/".into());
                (task.status, task.bytes_downloaded, task.total_bytes) = (status.clone(), *done, *total);
                task
            };
            let tasks: Vec<_> = tasks.iter().map(task).collect();
            let tasks: Vec<_> = tasks.iter().collect();
            first(&tasks).map(|first| summary(first, &tasks))
        };
        let some = |label: &str, part| Some(Shown { label: label.to_string(), part, paused: label == "Paused" });
        assert_eq!(says(&[]), None);
        assert_eq!(says(&[(Completed, 5, 5)]), None);
        // One that goes on later has bytes already
        assert_eq!(says(&[(Pending, 3, 8)]), some("Queued", 0.0));
        assert_eq!(says(&[(Choosing, 0, 0)]), some("Choose books", 0.0));
        assert_eq!(says(&[(Extracting, 8, 8)]), some("Processing", 1.0));

        assert_eq!(says(&[(Downloading, 0, 8)]), some("0%", 0.0));
        assert_eq!(says(&[(Downloading, 2, 8)]), some("25%", 0.25));
        assert_eq!(says(&[(Downloading, 1999, 2000)]), some("99%", 0.9995));
        assert_eq!(says(&[(Downloading, 8, 8)]), some("100%", 1.0));
        // More than was announced, or nothing was
        assert_eq!(says(&[(Downloading, 9, 8)]), some("100%", 1.0));
        assert_eq!(says(&[(Downloading, 5, 0)]), some("Downloading", 0.0));
        assert_eq!(says(&[(Downloading, u64::MAX, u64::MAX), (Downloading, 1, 1)]), some("100%", 1.0));

        // Books of one page: those that download count together, each up to its own size
        assert_eq!(says(&[(Downloading, 1, 2), (Downloading, 1, 6)]), some("25%", 0.25));
        assert_eq!(says(&[(Downloading, 9, 2), (Downloading, 0, 2)]), some("50%", 0.5));
        assert_eq!(says(&[(Downloading, 5, 0), (Downloading, 1, 4)]), some("25%", 0.25));
        // In any order, what runs goes first
        assert_eq!(says(&[(Pending, 0, 0), (Extracting, 9, 9), (Downloading, 1, 4)]), some("25%", 0.25));
        assert_eq!(says(&[(Pending, 0, 0), (Choosing, 0, 0), (Extracting, 9, 9)]), some("Processing", 1.0));
        assert_eq!(says(&[(Pending, 0, 0), (Choosing, 0, 0)]), some("Choose books", 0.0));

        // A paused one keeps its part, if its size is known, and goes last
        assert_eq!(says(&[(Paused, 2, 8)]), some("Paused", 0.25));
        assert_eq!(says(&[(Paused, 5, 0)]), some("Paused", 0.0));
        assert_eq!(says(&[(Paused, 1, 2), (Paused, 1, 6), (Completed, 5, 5)]), some("Paused", 0.25));
        assert_eq!(says(&[(Paused, 2, 8), (Pending, 0, 0)]), some("Queued", 0.0));
        assert_eq!(says(&[(Paused, 2, 8), (Choosing, 0, 0)]), some("Choose books", 0.0));
        assert_eq!(says(&[(Paused, 2, 8), (Extracting, 9, 9)]), some("Processing", 1.0));
        assert_eq!(says(&[(Paused, 8, 8), (Downloading, 1, 4)]), some("25%", 0.25));
    }

    /// A selection after clicks with these modifiers on comics of `len`
    fn clicked(len: usize, clicks: &[(usize, Modifiers)]) -> Vec<usize> {
        let (comics, mut selection) = (comics(len), Selection::default());
        for (index, modifiers) in clicks {
            let opens = selection.click(&comics, *index, *modifiers);
            assert_eq!(opens, modifiers.is_empty() && *index < len);
        }
        (0..len).filter(|i| selection.has(&comics[*i])).collect()
    }

    fn comics(len: usize) -> Vec<ComicResult> {
        (0..len).map(|n| ComicResult { page_url: format!("https://page/{n}"), ..ComicResult::default() }).collect()
    }

    const PLAIN: Modifiers = Modifiers::empty();
    const CTRL: Modifiers = Modifiers::COMMAND;
    const SHIFT: Modifiers = Modifiers::SHIFT;

    #[test]
    fn a_plain_click_leaves_the_selection() {
        assert!(clicked(9, &[(2, PLAIN)]).is_empty());
        assert_eq!(clicked(9, &[(2, CTRL), (5, PLAIN)]), [2]);
        assert_eq!(clicked(9, &[(2, CTRL), (5, CTRL), (7, CTRL)]), [2, 5, 7]);
        assert_eq!(clicked(9, &[(2, CTRL), (5, CTRL), (2, CTRL)]), [5]);
        // Not there
        assert_eq!(clicked(9, &[(2, CTRL), (9, PLAIN)]), [2]);
    }

    #[test]
    fn shift_selects_from_the_last_other_click() {
        assert_eq!(clicked(9, &[(2, PLAIN), (5, SHIFT)]), [2, 3, 4, 5]);
        assert_eq!(clicked(9, &[(5, PLAIN), (2, SHIFT)]), [2, 3, 4, 5]);
        assert_eq!(clicked(9, &[(5, PLAIN), (5, SHIFT)]), [5]);
        // The start stays
        assert_eq!(clicked(9, &[(5, PLAIN), (8, SHIFT), (4, SHIFT)]), [4, 5]);
        assert_eq!(clicked(9, &[(0, PLAIN), (5, CTRL), (7, SHIFT)]), [5, 6, 7]);
        // The box of a comic counts Ctrl too
        assert_eq!(clicked(9, &[(5, CTRL), (7, SHIFT | CTRL)]), [5, 6, 7]);
        // Without one, it selects only that, and is the start of the next range
        assert_eq!(clicked(9, &[(3, SHIFT)]), [3]);
        assert_eq!(clicked(9, &[(3, SHIFT), (4, SHIFT)]), [3, 4]);
    }

    #[test]
    fn cards_are_never_squeezed() {
        assert_eq!([1200.0, 1200.0 - INSPECTOR, 640.0, 200.0].map(|width| columns(width, CARD)), [6, 4, 3, 1]);
        for width in 220..4000 {
            let (width, n) = (width as f32, columns(width as f32, CARD) as f32);
            assert!((width - 2.0 * SIDE - (n - 1.0) * GAP) / n >= CARD, "{width}");
        }
        assert_eq!(columns(BESIDE - INSPECTOR, CARD), 2);
    }

    #[test]
    fn cards_are_capped_and_fit_the_rows() {
        let limits = |columns, rows| Limits { columns, rows };
        // The window, without the bars above and below the results
        let of = |width: f32, height: f32, beside: f32, limits| Tiles::new(Size::new(width - beside, height - 146.0), limits);
        let default = Limits::of(&AppConfig::default());
        let columns = |width, height, limits| [0.0, INSPECTOR].map(|beside| of(width, height, beside, limits).columns);
        assert_eq!(columns(1200.0, 820.0, default), [6, 4]);
        assert_eq!(columns(2560.0, 1440.0, default), [6, 6]);
        // Without a limit it goes by the rows, or else by the least width
        assert_eq!(columns(2560.0, 1440.0, limits(None, Some(3))), [10, 8]);
        assert_eq!(columns(2560.0, 1440.0, limits(None, None)), [13, 11]);
        assert_eq!(columns(2560.0, 1440.0, limits(Some(12), None)), [12, 11]);
        // There the open comic is over the results
        assert_eq!((640.0 < BESIDE, of(640.0, 480.0, 0.0, default).columns), (true, 3));

        for (width, height) in [(640.0, 480.0), (1200.0, 820.0), (2560.0, 1440.0)] {
            for beside in [0.0, INSPECTOR].into_iter().filter(|beside| *beside == 0.0 || width >= BESIDE) {
                for most in std::iter::once(None).chain((2..=12).map(Some)) {
                    for rows in std::iter::once(None).chain((1..=6).map(Some)) {
                        let tiles = of(width, height, beside, limits(most, rows));
                        let say = format!("{width}x{height} - {beside}, {most:?} x {rows:?}: {tiles:?}");
                        assert!(tiles.columns <= most.unwrap_or(99) && tiles.width >= CARD, "{say}");
                        let (all, side) = (tiles.columns as f32 * (tiles.width + GAP) - GAP, tiles.side(width - beside));
                        assert!(side >= SIDE && (all + 2.0 * side - (width - beside)).abs() < 0.01, "{say}, {side}");
                        // What a cover has is always of the same form, but for less than two pixels
                        let cover = (tiles.width - FRAME, tiles.height - FOOTER);
                        assert!((cover.0 / COVER - cover.1).abs() < 1.01, "{say}");
                        // All rows are on screen, unless the cards are as small as they get
                        if let Some(rows) = rows.filter(|_| tiles.width > CARD) {
                            let high = rows as f32 * (tiles.height + GAP) - GAP + 2.0 * EDGE;
                            assert!(high <= height - 146.0, "{say}, {high}");
                        }
                    }
                }
            }
        }
        // In a large window it is the rows that count, and no more of them are there
        let tiles = of(2560.0, 1440.0, 0.0, default);
        assert!(4.0 * (tiles.height + GAP) > 1440.0 - 146.0 && tiles.side(2560.0) > 400.0, "{tiles:?}");
        assert_eq!(tiles, of(2560.0, 1440.0, INSPECTOR, default));
        // Not even a window of nothing breaks it
        assert_eq!(Tiles::new(Size::ZERO, default).columns, 1);
    }

    #[test]
    fn scrolling_within_a_row_changes_nothing_but_the_offset() {
        let mut browse = Browse::new(&AppConfig::default());
        (browse.comics, browse.page) = (comics(60), 1);
        let content = 2.0 * EDGE + 10.0 * 100.0 - GAP;
        let passes = |browse: &Browse, y| browse.passes(y, 300.0, content, (6, 100.0));
        assert!(passes(&browse, 0.0));
        browse.laid_out = Some((6, 100.0));
        let (mut told, mut last) = (0, 0.0);
        for y in 0..700 {
            last = y as f32;
            if passes(&browse, last) {
                (browse.top, browse.near) = browse.place(last, 300.0, content, 6);
                told += 1;
                // Not again for the same place
                assert!(!passes(&browse, last));
            }
        }
        // At most when a row comes to or leaves each of three edges
        assert!((7..=21).contains(&told), "{told}");
        assert_eq!((browse.offset.get(), browse.top), (last, 42));
        // The old offset is kept for the comic that is to stay in place
        assert!(browse.passes(5.0, 300.0, content, (4, 100.0)) && browse.offset.get() == last);
        // Only placeholders
        browse.comics.clear();
        assert!(!passes(&browse, 5.0) && browse.offset.get() == last);
    }

    #[test]
    fn a_clicked_comic_stays_in_place_as_the_cards_change() {
        let mut browse = Browse::new(&AppConfig::default());
        browse.comics = comics(60);
        let reflowed = |browse: &Browse, content, laid_out| browse.reflowed(300.0, content, laid_out).map(f32::round);
        // 10 rows of 100 pixels, of which 300 show from the sixth on
        let content = |rows: f32| 2.0 * EDGE + rows * 100.0 - GAP + MORE;
        (browse.offset, browse.top, browse.laid_out) = (Cell::new(EDGE + 500.0), 30, Some((6, 100.0)));
        assert_eq!(reflowed(&browse, content(10.0), (6, 100.0)), None);
        // Not if more were added below either
        assert_eq!(reflowed(&browse, content(12.0), (6, 100.0)), None);
        // The top comic is in row 7 of 15 then
        assert_eq!(reflowed(&browse, content(15.0), (4, 100.0)), Some(EDGE + 700.0));
        // As many beside each other, but twice as high
        assert_eq!(reflowed(&browse, content(20.0), (6, 200.0)), Some(EDGE + 1000.0));
        // The clicked one was 100 below the top, and is in row 9
        browse.selection.click(&comics(60), 38, PLAIN);
        assert_eq!(reflowed(&browse, content(15.0), (4, 100.0)), Some(EDGE + 800.0));
        // One that is not on screen does not count
        browse.selection.click(&comics(60), 0, PLAIN);
        assert_eq!(reflowed(&browse, content(15.0), (4, 100.0)), Some(EDGE + 700.0));
        // Nor is it scrolled past the end
        browse.selection.click(&comics(60), 59, PLAIN);
        (browse.offset, browse.top) = (Cell::new(content(10.0) - 300.0), 42);
        assert_eq!(reflowed(&browse, content(3.0), (20, 100.0)), Some(content(3.0) - 300.0));
    }
}
