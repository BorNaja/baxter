//! The Browse view: feeds, search, filters and the grid of covers.

use super::state::{Action, App, Cover, Message, View};
use super::theme;
use crate::config::AppConfig;
use crate::filter;
use crate::ownership::{Owned, Source};
use crate::scraper::{self, Batch, ComicResult, FeedSource};
use anyhow::Result;
use iced::widget::{
    button, center, column, container, grid, image, operation, row, scrollable, space, text, text_input, tooltip,
};
use iced::{Center, ContentFit, Element, Fill, Task, task};
use std::collections::HashSet;

/// Fetch pages of the site until this many comics are there
const PAGE_SIZE: usize = 12;
const GRID: &str = "grid";

/// The earliest year, and the lowest and highest issue
type Filters = [Option<u32>; 3];

/// A page on its way
pub struct Load {
    id: u64,
    feed: FeedSource,
    filters: Filters,
    starts: Vec<u32>,
    _task: task::Handle,
}

pub struct Browse {
    /// The feed whose page is shown, with which filters
    feed: FeedSource,
    filters: Filters,
    pub comics: Vec<ComicResult>,
    /// For each comic
    owned: Vec<Option<Owned>>,
    /// The page of the site that each page up to this one starts from: filters, and
    /// posts that are no comics, make them differ
    starts: Vec<u32>,
    /// The one the next page starts from, unless this is the last
    next: Option<u32>,
    pub loading: Option<Load>,
    pub query: String,
    /// The text of the filters
    pub typed: [String; 3],
}

impl Browse {
    pub fn new(config: &AppConfig) -> Self {
        Self {
            feed: FeedSource::Latest,
            filters: Filters::default(),
            comics: Vec::new(),
            owned: Vec::new(),
            starts: Vec::new(),
            next: None,
            loading: None,
            query: String::new(),
            typed: [config.date, config.min, config.max].map(|n| n.map(|n| n.to_string()).unwrap_or_default()),
        }
    }

    pub fn type_filter(&mut self, index: usize, value: String) {
        if value.len() <= 6 && value.bytes().all(|b| b.is_ascii_digit()) {
            self.typed[index] = value;
        }
    }

    /// The feed on its way, or else the one shown
    fn target(&self) -> &FeedSource {
        self.loading.as_ref().map_or(&self.feed, |l| &l.feed)
    }
}

impl App {
    pub fn open_feed(&mut self, feed: FeedSource) -> Task<Message> {
        self.view = View::Browse;
        let filters = [0, 1, 2].map(|i| self.browse.typed[i].parse().ok());
        self.load_feed(feed, filters, vec![1])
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
        let mut starts = self.browse.starts.clone();
        starts.pop();
        if starts.is_empty() {
            return Task::none();
        }
        self.load_feed(self.browse.feed.clone(), self.browse.filters, starts)
    }

    pub fn next_page(&mut self) -> Task<Message> {
        let Some(next) = self.browse.next else { return Task::none() };
        let starts = [&self.browse.starts[..], &[next]].concat();
        self.load_feed(self.browse.feed.clone(), self.browse.filters, starts)
    }

    /// Load the page that starts from the last of `starts`, instead of one on its way
    fn load_feed(&mut self, feed: FeedSource, filters: Filters, starts: Vec<u32>) -> Task<Message> {
        let id = self.next_id();
        let from = starts.last().copied().unwrap_or(1);
        // New posts push old ones onto the next page
        let seen: HashSet<String> = match starts.len() > self.browse.starts.len() && feed == self.browse.feed {
            true => self.browse.comics.iter().map(|c| c.page_url.clone()).collect(),
            false => HashSet::new(),
        };
        let (client, source) = (self.client.clone(), feed.clone());
        let fetch = async move {
            let [year, min, max] = filters;
            let keep = |c: &ComicResult| filter::matches(&c.title, year, min, max);
            let result = scraper::gather(from, PAGE_SIZE, seen, keep, |page| scraper::fetch_feed(&client, &source, page)).await;
            Message::Feed { id, result }
        };
        let (task, handle) = Task::future(fetch).abortable();
        self.browse.loading = Some(Load { id, feed, filters, starts, _task: handle.abort_on_drop() });
        task
    }

    /// An error leaves the page that is shown
    pub fn show_feed(&mut self, id: u64, result: Result<Batch>) -> Task<Message> {
        let Some(load) = self.browse.loading.take_if(|l| l.id == id) else { return Task::none() };
        let batch = match result {
            Ok(batch) => batch,
            Err(e) => {
                self.error = Some(format!("Cannot load {}: {e:#}", load.feed.label()));
                return Task::none();
            }
        };
        if batch.comics.is_empty() && batch.end && load.starts.len() > 1 {
            // The page before was the last one
            self.browse.next = None;
            return Task::none();
        }
        self.browse.next = (!batch.end).then_some(batch.next);
        self.browse.feed = load.feed;
        self.browse.filters = load.filters;
        self.browse.starts = load.starts;
        self.browse.comics = batch.comics;
        self.mark_owned();
        let top = operation::scroll_to(GRID, scrollable::AbsoluteOffset { x: 0.0, y: 0.0 });
        Task::batch([top, self.load_covers()])
    }

    /// Look up anew which comics of the page are owned
    pub fn mark_owned(&mut self) {
        self.browse.owned = self.browse.comics.iter().map(|c| self.owned(&c.title, &c.page_url)).collect();
    }
}

pub fn view(app: &App) -> Element<'_, Action> {
    let browse = &app.browse;
    column![controls(browse), container(results(app)).height(Fill), pages(browse)].into()
}

fn controls(browse: &Browse) -> Element<'_, Action> {
    let feeds = FeedSource::TABS.iter().map(|feed| {
        let style = theme::tab(browse.target() == feed);
        button(text(feed.label()).size(14)).padding([6, 12]).style(style).on_press(Action::Feed(feed.clone())).into()
    });
    let search = text_input("Search getcomics.org", &browse.query)
        .on_input(Action::Query)
        .on_submit(Action::Search)
        .style(theme::input)
        .padding([7, 12])
        .size(14);
    let filter = |index: usize, hint: &'static str, width: f32| {
        text_input(hint, &browse.typed[index])
            .on_input(move |value| Action::Filter(index, value))
            .on_submit(Action::ApplyFilters)
            .style(theme::input)
            .padding([5, 10])
            .size(13)
            .width(width)
    };
    let small = |label, action| button(text(label).size(13)).padding([5, 12]).style(theme::secondary).on_press(action);
    let filters = row![
        text("Filters").size(13).color(theme::MUTED),
        filter(0, "From year", 100.0),
        filter(1, "Issue from", 100.0),
        filter(2, "Issue to", 100.0),
        small("Apply", Action::ApplyFilters),
        small("Clear", Action::ClearFilters),
    ];
    column![row![row(feeds).spacing(4), search].spacing(16).align_y(Center), filters.spacing(8).align_y(Center),]
        .spacing(10)
        .padding([12, 20])
        .into()
}

fn results(app: &App) -> Element<'_, Action> {
    let browse = &app.browse;
    if browse.comics.is_empty() {
        let note = match (&browse.loading, browse.starts.is_empty(), browse.next) {
            (Some(_), ..) => "Loading...",
            (None, true, _) => "Nothing loaded",
            (None, false, None) => "No comics found",
            (None, false, Some(_)) => "No comics match so far. Next looks further.",
        };
        let mut content = column![text(note).color(theme::MUTED)].spacing(12).align_x(Center);
        if browse.loading.is_none() && browse.starts.is_empty() {
            let retry = Action::Feed(browse.feed.clone());
            content = content.push(button("Try again").style(theme::secondary).on_press(retry));
        }
        return center(content).into();
    }
    let cards = browse.comics.iter().zip(&browse.owned).enumerate().map(|(index, (comic, owned))| card(app, index, comic, owned));
    let cards = grid(cards).fluid(220).spacing(14).height(grid::aspect_ratio(220, 390));
    scrollable(container(cards).padding([4, 20])).id(GRID).width(Fill).height(Fill).into()
}

fn card<'a>(app: &'a App, index: usize, comic: &'a ComicResult, owned: &'a Option<Owned>) -> Element<'a, Action> {
    let facts: Vec<&str> = [&comic.year, &comic.size].into_iter().flatten().map(String::as_str).collect();
    let facts = text(facts.join("  |  ")).size(12).color(theme::MUTED);
    let content = column![
        cover(app, comic.thumbnail_url.as_deref()),
        container(text(&comic.title).size(14)).height(38).clip(true),
        row![facts, space().width(Fill)].push(owned.as_ref().map(badge)).height(20).align_y(Center),
    ];
    button(content.spacing(6)).padding(8).width(Fill).height(Fill).style(theme::card).on_press(Action::Open(index)).into()
}

/// The cover at `url` in all the space there is, or a placeholder for it
pub fn cover<'a>(app: &'a App, url: Option<&str>) -> Element<'a, Action> {
    let note = match url.and_then(|url| app.cover(url)) {
        Some(Cover::Ready(handle)) => {
            return image(handle).content_fit(ContentFit::Cover).border_radius(6).width(Fill).height(Fill).into();
        }
        Some(Cover::Loading { .. }) => "Loading cover",
        Some(Cover::Failed) | None => "No cover",
    };
    container(text(note).size(12)).center(Fill).style(theme::placeholder).into()
}

pub fn badge(owned: &Owned) -> Element<'_, Action> {
    let (label, color) = match owned.source {
        Source::Komga => ("[Komga]", theme::KOMGA),
        Source::Local => ("[Local]", theme::SUCCESS),
    };
    let badge = container(text(label).size(11)).padding([1, 6]).style(theme::badge(color));
    let reason = container(text(&owned.reason).size(12)).padding(8).max_width(320).style(theme::panel);
    tooltip(badge, reason, tooltip::Position::Top).into()
}

fn pages(browse: &Browse) -> Element<'_, Action> {
    let idle = browse.loading.is_none();
    let turn = |label, action, possible: bool| {
        button(text(label).size(14)).padding([6, 16]).style(theme::secondary).on_press_maybe((idle && possible).then_some(action))
    };
    let shown = match &browse.loading {
        Some(load) => format!("Loading {}, page {}...", load.feed.label(), load.starts.len()),
        None if browse.starts.is_empty() => String::new(),
        None => format!("{}, page {}", browse.feed.label(), browse.starts.len()),
    };
    let bar = row![
        turn("Prev", Action::PreviousPage, browse.starts.len() > 1),
        container(text(shown).size(13).color(theme::MUTED)).center_x(Fill),
        turn("Next", Action::NextPage, browse.next.is_some()),
    ];
    container(bar.align_y(Center)).padding([10, 20]).style(theme::bar).into()
}
