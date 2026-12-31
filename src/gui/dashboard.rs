//! The Downloads view: how the queue is doing, its rows, and the inspector of the selected
//! download beside them. What runs and when is up to [`super::downloads`].

use super::browse::empty;
use super::detail::close;
use super::downloads::duration;
use super::sparkline::sparkline;
use super::state::{Action, App, Cover, Message, View};
use super::theme::{self, Tone};
use crate::cbz::Cbz;
use crate::comicvine;
use crate::config::{self, AppConfig};
use crate::download::{self, DownloadStatus, DownloadTask, MirrorState, Step};
use crate::history::{self, State};
use crate::peek;
use crate::rsync::SyncState;
use crate::scraper::SourceType;
use iced::font::{Font, Weight};
use iced::widget::{
    Column, Row, button, column, container, image, opaque, pick_list, progress_bar, responsive, row, scrollable, space, stack,
    text, text_input, tooltip,
};
use iced::{Center, ContentFit, Element, Fill, Length, Task, padding};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::{self, Display};
use std::path::PathBuf;
use std::time::Duration;
use tokio::task::spawn_blocking;

/// How often the speeds are noted for the charts
pub const SAMPLE: Duration = Duration::from_secs(1);
/// How many of them are kept: a minute
const SAMPLES: usize = 60;
/// After how many samples the free space is looked at again
const DISK_EVERY: u32 = 15;
/// Largest size of the covers here, in pixels. In the inspector they are half as large.
const THUMB: (u32, u32) = (240, 360);
/// How many covers are loaded at once at most, at up to 0.35 MB each
const MAX_THUMBS: usize = 100;
const DAY: u64 = 24 * 60 * 60;

const INSPECTOR: f32 = 340.0;
/// The least width at which the inspector is beside the rows, not over them
const BESIDE: f32 = 1040.0;
/// The least width and height at which there is room for the cards
const ROOMY: (f32, f32) = (900.0, 520.0);

const BOLD: Font = Font { weight: Weight::Bold, ..Font::DEFAULT };

/// Which downloads are listed
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Filter {
    #[default]
    All,
    Active,
    Queued,
    Completed,
    Failed,
}

impl Filter {
    const ALL: [(Self, &'static str); 5] = [
        (Self::All, "All"),
        (Self::Active, "Active"),
        (Self::Queued, "Queued"),
        (Self::Completed, "Completed"),
        (Self::Failed, "Failed"),
    ];

    fn has(self, task: &DownloadTask) -> bool {
        use DownloadStatus::{Cancelled, Choosing, Completed, Downloading, Extracting, Failed, LinksSaved, Paused, Pending};
        match self {
            Self::All => true,
            Self::Active => matches!(task.status, Downloading | Extracting),
            Self::Queued => matches!(task.status, Pending | Paused | Choosing),
            Self::Completed => task.status == Completed,
            Self::Failed => matches!(task.status, Failed | Cancelled | LinksSaved),
        }
    }
}

/// How the listed downloads are sorted. It does not change which one is next.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Order {
    /// In that of the queue
    #[default]
    Priority,
    Newest,
    Title,
    Size,
}

impl Display for Order {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::Priority => "Sort: Priority",
            Self::Newest => "Sort: Newest",
            Self::Title => "Sort: Title",
            Self::Size => "Sort: Size",
        })
    }
}

/// Where a waiting download goes in the queue
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Place {
    First,
    Earlier,
    Later,
}

/// A speed limit as the list of them names it, in KiB per second
#[derive(Clone, Copy, PartialEq)]
struct Limit(u64);

impl Limit {
    const ALL: [Self; 7] = [Self(0), Self(256), Self(512), Self(1024), Self(2048), Self(5120), Self(10240)];
}

impl Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.0 {
            0 => f.write_str("Speed limit: Unlimited"),
            kib => write!(f, "Speed limit: {}/s", download::size(kib.saturating_mul(1024))),
        }
    }
}

/// What the Downloads view knows besides the downloads
#[derive(Default)]
pub struct Dashboard {
    pub filter: Filter,
    pub query: String,
    pub order: Order,
    pub selected: Option<u64>,
    pub log_open: bool,
    /// The speeds of the last minute, in bytes per second: of all downloads, and of each
    total: VecDeque<f32>,
    speeds: HashMap<u64, VecDeque<f32>>,
    ticks: u32,
    /// Small covers by URL, while the view is shown
    pub thumbs: HashMap<String, Cover>,
    /// The finished downloads that Komga has, and as what
    pub shelved: HashMap<u64, String>,
    /// What checks of finished downloads found; None while one runs
    pub checks: HashMap<u64, Option<Result<String, String>>>,
    /// How many bytes are free where comics are saved
    pub free: Option<u64>,
    /// That is being looked at
    pub asking: bool,
    /// How many bytes came in since the start
    pub received: u64,
}

fn note(samples: &mut VecDeque<f32>, speed: f32) {
    if samples.len() == SAMPLES {
        samples.pop_front();
    }
    samples.push_back(speed);
}

impl App {
    /// Note how fast the downloads are now
    pub fn sample(&mut self) -> Task<Message> {
        let dashboard = &mut self.dashboard;
        let listed: HashSet<u64> = self.downloads.iter().map(|t| t.id).collect();
        dashboard.speeds.retain(|id, _| listed.contains(id));
        let mut total = 0.0;
        for task in self.downloads.iter().filter(|t| Filter::Active.has(t)) {
            let speed = task.speed().unwrap_or_default() as f32;
            total += speed;
            note(dashboard.speeds.entry(task.id).or_default(), speed);
        }
        note(&mut dashboard.total, total);
        dashboard.ticks += 1;
        let look = self.view == View::Downloads && dashboard.ticks.is_multiple_of(DISK_EVERY);
        if look { self.look_at_disk() } else { Task::none() }
    }

    /// Ask how much is free where comics are saved. One look at a time, as its drive may never answer.
    pub fn look_at_disk(&mut self) -> Task<Message> {
        if std::mem::replace(&mut self.dashboard.asking, true) {
            return Task::none();
        }
        let folder = self.config.output_path();
        // It may not have been made yet
        let look = move || folder.ancestors().find_map(|dir| fs4::available_space(dir).ok());
        Task::future(async move { Message::Free(spawn_blocking(look).await.ok().flatten()) })
    }

    /// Load the small covers of the selected download and of the first ones that are listed, and drop
    /// those of others
    pub fn load_thumbs(&mut self) -> Task<Message> {
        let mut seen = HashSet::new();
        let selected = self.downloads.iter().find(|t| Some(t.id) == self.dashboard.selected);
        let urls = selected.into_iter().chain(self.rows()).filter_map(|t| t.cover.clone());
        let wanted: Vec<String> = urls.filter(|url| seen.insert(url.clone())).take(MAX_THUMBS).collect();
        let thumbs = &mut self.dashboard.thumbs;
        thumbs.retain(|url, _| seen.contains(url));
        let mut tasks = Vec::new();
        for url in wanted {
            if thumbs.contains_key(&url) {
                continue;
            }
            let (covers, key) = (self.covers.clone(), url.clone());
            let load = async move {
                let small = async {
                    let cover = covers.load(&url).await?;
                    Ok(spawn_blocking(move || cover.thumbnail(THUMB.0, THUMB.1).into_rgba8()).await?)
                };
                let pixels = small.await;
                let result = pixels.map(|p| image::Handle::from_rgba(p.width(), p.height(), p.into_raw()));
                Message::Thumb { url, result }
            };
            let (task, handle) = Task::future(load).abortable();
            thumbs.insert(key, Cover::Loading { _task: handle.abort_on_drop() });
            tasks.push(task);
        }
        Task::batch(tasks)
    }

    /// Read and decode all pages of a finished download again
    pub fn verify(&mut self, id: u64) -> Task<Message> {
        let files = self.downloads.iter().find(|t| t.id == id).and_then(|t| peek::files(t).ok());
        let Some(files) = files.filter(|_| !matches!(self.dashboard.checks.get(&id), Some(None))) else {
            return Task::none();
        };
        self.dashboard.checks.insert(id, None);
        Task::future(async move {
            let checked = spawn_blocking(move || verify(files)).await;
            Message::Verified { id, result: checked.unwrap_or_else(|_| Err("The check crashed".into())) }
        })
    }

    /// The listed downloads that the filter and search let through, in the picked order
    pub(super) fn rows(&self) -> Vec<&DownloadTask> {
        let Dashboard { filter, query, order, .. } = &self.dashboard;
        let query = query.trim().to_lowercase();
        let mut rows = self.by_turn();
        rows.retain(|t| filter.has(t) && t.title.to_lowercase().contains(&query));
        match order {
            // Paused ones where they are in the queue, as they can be moved in it
            Order::Priority => {
                let place = |id| self.downloads.iter().position(|t| t.id == id);
                rows.sort_by_key(|t| match (Filter::Active.has(t), Filter::Queued.has(t)) {
                    (true, _) => (0, None),
                    (_, true) => (1, place(t.id)),
                    _ => (2, None),
                });
            }
            Order::Newest => rows.sort_by_key(|t| std::cmp::Reverse(t.id)),
            Order::Title => rows.sort_by_key(|t| t.title.to_lowercase()),
            Order::Size => rows.sort_by_key(|t| std::cmp::Reverse(t.total_bytes)),
        }
        rows
    }

    /// How fast all downloads are together, and how long what is known to be left of them takes
    fn pace(&self) -> (f64, Option<Duration>) {
        let running = || self.downloads.iter().filter(|t| t.status == DownloadStatus::Downloading);
        let speed: f64 = running().filter_map(DownloadTask::speed).sum();
        let left: u64 = running().map(|t| t.total_bytes.saturating_sub(t.bytes_downloaded)).sum();
        let known = speed > 0.0 && left > 0;
        (speed, known.then(|| Duration::from_secs_f64((left as f64 / speed).min(DAY as f64))))
    }

    fn count(&self, filter: Filter) -> usize {
        self.downloads.iter().filter(|t| filter.has(t)).count()
    }

    /// The downloads of the last day that finished, and their size. Those that were cleared count too.
    fn finished_today(&self) -> (usize, u64) {
        let since = history::now().saturating_sub(DAY);
        let today =
            self.history.entries.iter().filter(|e| e.state == State::Finished && e.completed_at.is_some_and(|at| at >= since));
        today.fold((0, 0), |(count, bytes), e| (count + 1, bytes + e.total_bytes))
    }
}

/// Blocks while it reads every page
fn verify(files: Vec<PathBuf>) -> Result<String, String> {
    let mut pages = 0;
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let mut book = Cbz::open(&path).map_err(|e| format!("{name}: {e:#}"))?;
        book.verify(&|| false).map_err(|e| format!("{name}: {e:#}"))?;
        pages += book.pages().len();
    }
    Ok(format!("All {pages} pages are intact"))
}

fn per_second(speed: f64) -> String {
    format!("{}/s", download::size(speed as u64))
}

fn small<'a>(line: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(line).size(theme::CAPTION)
}

fn muted<'a>(line: impl text::IntoFragment<'a>) -> text::Text<'a> {
    small(line).style(theme::muted)
}

pub fn view(app: &App) -> Element<'_, Action> {
    responsive(|size| {
        let roomy = size.width >= ROOMY.0 && size.height >= ROOMY.1;
        let selected = app.dashboard.selected.and_then(|id| app.downloads.iter().find(|t| t.id == id));
        let beside = if selected.is_some() && size.width >= BESIDE { INSPECTOR } else { 0.0 };
        let list = container(list(app, size.width - beside < ROOMY.0)).padding(padding::right(beside)).height(Fill);
        // On top in any case, so that the rows keep their place in the tree, and so how far they are scrolled
        let inspector = selected.map(|task| container(opaque(inspector(app, task))).align_right(Fill).height(Fill));
        column![
            container(overview(app, roomy)).padding([theme::M, theme::XL]),
            theme::line(),
            container(filters(app, size.width < ROOMY.0)).padding([theme::S, theme::XL]),
            theme::line(),
            stack![list].push(inspector),
            theme::line(),
            status_bar(app, size.width < ROOMY.0),
        ]
        .into()
    })
    .into()
}

/// The cards, if there is room for them, and what can be done with all downloads
fn overview(app: &App, roomy: bool) -> Element<'_, Action> {
    let controls = controls(app);
    if !roomy {
        return controls.wrap().vertical_spacing(theme::S).into();
    }
    let controls = container(controls.wrap().vertical_spacing(theme::S)).center_y(Fill);
    let card = |label, value: String, note: String, ink: theme::Ink| {
        let value = text(value).size(theme::HEADING).font(BOLD).style(ink);
        column![muted(label), value, muted(note).wrapping(text::Wrapping::None)].spacing(theme::XS)
    };
    let framed = |content: Element<'static, Action>, filter| {
        let content = container(content).clip(true);
        button(content)
            .padding([theme::S, theme::M])
            .width(Fill)
            .height(Fill)
            .style(theme::tile)
            .on_press(Action::ShowDownloads(filter))
    };
    let (speed, left) = app.pace();
    let pace = match (speed > 0.0, left) {
        (true, Some(left)) => format!("{} · {} left", per_second(speed), duration(left)),
        (true, None) => per_second(speed),
        _ => "Nothing is downloading".into(),
    };
    let active = app.count(Filter::Active);
    let chart = (!app.active.is_empty()).then(|| {
        let samples = app.dashboard.total.iter().copied().collect();
        container(sparkline(samples, SAMPLES, 26.0, theme::success_color)).width(56).align_bottom(Fill)
    });
    let live = row![card("Active", counted(active, "download"), pace, text::default).width(Fill)].push(chart).spacing(theme::S);

    let slots = app.config.concurrent_downloads();
    let count = |status| app.downloads.iter().filter(|t| t.status == status).count();
    let queued = match count(DownloadStatus::Paused) {
        0 => format!("{} of {slots} slots in use", app.active.len()),
        paused => format!("{paused} paused"),
    };
    let queued = card("Queued", counted(app.count(Filter::Queued), "download"), queued, text::default);

    let (today, bytes) = app.finished_today();
    let done = card("Completed", format!("{today} in 24 h"), format!("{} in all", download::size(bytes)), text::default);

    let (note, ink): (_, theme::Ink) = match count(DownloadStatus::Failed) {
        0 => ("Nothing to retry", text::default),
        _ => ("Show them to retry", theme::danger),
    };
    let failed = card("Failed", counted(app.count(Filter::Failed), "download"), note.into(), ink);
    row![
        framed(live.into(), Filter::Active),
        framed(queued.into(), Filter::Queued),
        framed(done.into(), Filter::Completed),
        framed(failed.into(), Filter::Failed),
        container(controls).width(312),
    ]
    .spacing(theme::M)
    .height(82)
    .into()
}

fn counted(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

fn act<'a>(label: impl text::IntoFragment<'a>, action: Option<Action>) -> button::Button<'a, Action> {
    button(small(label)).padding(theme::CONTROL).style(theme::secondary).on_press_maybe(action)
}

fn controls(app: &App) -> Row<'_, Action> {
    let any = |which: &dyn Fn(&DownloadTask) -> bool| app.downloads.iter().any(which);
    let pause = any(&DownloadTask::can_pause).then_some(Action::PauseAll);
    let resume = any(&|t| app.can_resume(t)).then_some(Action::ResumeAll);
    let clear = any(&|t| t.is_finished() && app.can_clear(t)).then_some(Action::ClearFinished);
    let picked = Limit(app.settings.speed_limit());
    // One from the file may be another
    let limits: Vec<Limit> = Limit::ALL.into_iter().chain((!Limit::ALL.contains(&picked)).then_some(picked)).collect();
    let limit = pick_list(limits, Some(picked), |limit| Action::LimitSpeed(limit.0))
        .style(theme::picker)
        .menu_style(theme::picker_menu)
        .padding(theme::CONTROL)
        .text_size(theme::CAPTION);
    let sync = app.can_rsync().then(|| {
        let waiting = app.downloads.iter().filter(|t| t.can_sync()).count();
        let label = match (waiting, &app.syncing) {
            (0, Some(_)) => "Syncing…".to_string(),
            (0, None) => "All synced".to_string(),
            (n, _) => format!("Sync ({n})"),
        };
        act(label, (waiting > 0).then_some(Action::Sync)).style(theme::primary)
    });
    row![act("Pause all", pause), act("Resume all", resume), act("Clear completed", clear), limit].push(sync).spacing(theme::S)
}

fn filters(app: &App, narrow: bool) -> Element<'_, Action> {
    let dashboard = &app.dashboard;
    let pills = Filter::ALL.map(|(filter, label)| {
        let style = theme::nav(dashboard.filter == filter);
        let label = small(format!("{label} ({})", app.count(filter)));
        button(label).padding(theme::SEGMENT).style(style).on_press(Action::ShowDownloads(filter)).into()
    });
    let pills = container(row(pills).spacing(theme::XXS)).padding(theme::XXS).style(theme::group);
    let search = text_input("Search downloads", &dashboard.query)
        .on_input(Action::FindDownloads)
        .style(theme::input)
        .padding(theme::CONTROL)
        .size(theme::LABEL);
    let orders =
        pick_list([Order::Priority, Order::Newest, Order::Title, Order::Size], Some(dashboard.order), Action::OrderDownloads)
            .style(theme::picker)
            .menu_style(theme::picker_menu)
            .padding(theme::CONTROL)
            .text_size(theme::CAPTION);
    let komga = dashboard.filter == Filter::Completed && app.config.komga().is_some();
    let komga = komga.then(|| act("Refresh Komga", Some(Action::RefreshKomga)));
    let retry = (dashboard.filter == Filter::Failed).then(|| {
        let any = app.downloads.iter().any(|t| t.status == DownloadStatus::Failed && app.has_stopped(t));
        act("Retry all failed", any.then_some(Action::RetryFailed))
    });
    let tools = row![orders].push(komga).push(retry).spacing(theme::S).align_y(Center);
    match narrow {
        false => row![pills, search, tools].spacing(theme::M).align_y(Center).into(),
        true => column![pills, row![search, tools].spacing(theme::S).align_y(Center)].spacing(theme::S).into(),
    }
}

fn list(app: &App, narrow: bool) -> Element<'_, Action> {
    // The drive they are on may take a while to answer
    let looking = app.recovery.as_ref().is_some_and(|_| !app.downloads.is_empty());
    let notes =
        column![]
            .push((!app.history.is_recorded()).then(|| {
                small("The download history cannot be saved, so this list is gone once baxter closes").style(theme::danger)
            }))
            .push(looking.then(|| muted("Looking at what earlier downloads left…")));
    if app.downloads.is_empty() {
        let start = ("Browse comics", Action::Show(View::Browse));
        let empty = empty("No downloads yet", "Open a comic in Browse and download it. It then shows up here.", Some(start));
        return column![notes, empty].padding([theme::S, theme::XL]).into();
    }
    let rows = app.rows();
    if rows.is_empty() {
        let empty = match app.dashboard.query.trim() {
            "" => {
                let label = Filter::ALL.iter().find(|(filter, _)| *filter == app.dashboard.filter).map_or("", |(_, label)| label);
                let all = ("Show all", Action::ShowDownloads(Filter::All));
                empty(format!("No {} downloads", label.to_lowercase()), "The others are under All.", Some(all))
            }
            _ => {
                let clear = ("Clear search", Action::FindDownloads(String::new()));
                empty("No downloads match the search", "Only titles under the picked filter are searched.", Some(clear))
            }
        };
        return column![notes, empty].padding([theme::S, theme::XL]).into();
    }
    let hidden = app.downloads.len() - app.listed().count();
    let hidden = (hidden > 0).then(|| muted(format!("{hidden} older downloads are not shown")));
    let rows = column(rows.into_iter().map(|t| column![entry(app, t, narrow), theme::line()].spacing(theme::XS).into()));
    let rows = rows.spacing(theme::XS);
    scrollable(column![notes, rows].push(hidden).spacing(theme::S).padding([theme::S, theme::XL])).width(Fill).height(Fill).into()
}

/// The cover of a download, or the first letter of its title
fn thumb<'a>(app: &'a App, task: &DownloadTask, width: f32, height: f32) -> Element<'a, Action> {
    match task.cover.as_ref().map(|url| app.dashboard.thumbs.get(url)) {
        Some(Some(Cover::Ready(handle))) => {
            image(handle).content_fit(ContentFit::Cover).border_radius(4).width(width).height(height).into()
        }
        Some(Some(Cover::Loading { .. })) => container(space()).width(width).height(height).style(theme::skeleton).into(),
        _ => {
            let letter = task.title.chars().next().unwrap_or('?').to_string();
            let letter = text(letter).size(width * 0.4).font(BOLD);
            container(letter).center_x(width).center_y(height).style(theme::placeholder).into()
        }
    }
}

fn publisher(task: &DownloadTask) -> Option<&'static str> {
    match comicvine::publisher_hint(&task.url)? {
        "marvel" => Some("Marvel"),
        _ => Some("DC Comics"),
    }
}

/// Such as "CBZ", once it is known
fn format(task: &DownloadTask) -> Option<String> {
    let [file] = &task.saved.as_ref()?.paths[..] else { return None };
    Some(file.extension()?.to_str()?.to_uppercase())
}

/// What is known of the comic, in a line
fn facts(task: &DownloadTask) -> String {
    let size = (task.total_bytes > 0).then(|| download::size(task.total_bytes));
    let year = task.meta.volume_year.map(|year| format!("Since {year}"));
    let facts: Vec<String> = [year, publisher(task).map(String::from), size, format(task)].into_iter().flatten().collect();
    if facts.is_empty() { "Size not known yet".into() } else { facts.join(" · ") }
}

/// As "240 / 375 MiB"
pub(super) fn amount(task: &DownloadTask) -> Option<String> {
    match (task.bytes_downloaded, task.total_bytes) {
        (0, 0) => None,
        (done, 0) => Some(download::size(done)),
        (done, total) => {
            let (unit, name) = download::unit(total);
            Some(format!("{} / {} {name}", download::amount_in(done, unit), download::amount_in(total, unit)))
        }
    }
}

/// How long ago that was, in a word
fn ago(seconds: u64) -> String {
    match seconds {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..DAY => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / DAY),
    }
}

/// What there is to say of a download beside its status, in a line
fn state(app: &App, task: &DownloadTask) -> String {
    let percent = || (task.total_bytes > 0).then(|| format!("{}%", task.progress_percent() as u8));
    let parts: Vec<Option<String>> = match task.status {
        DownloadStatus::Downloading | DownloadStatus::Extracting if task.step.is_some() => {
            vec![task.step.map(|step| step.label().into())]
        }
        DownloadStatus::Downloading if task.mirrors.is_empty() => vec![Some("Looking for mirrors".into())],
        DownloadStatus::Downloading => {
            let left = task.time_left().map(|left| format!("{} left", duration(left)));
            vec![percent(), task.speed().map(per_second), amount(task), left]
        }
        DownloadStatus::Pending => {
            let place = app.downloads.iter().filter(|t| t.status == DownloadStatus::Pending).position(|t| t.id == task.id);
            let wait = if app.is_held(task.id) { "Looking at its files" } else { "Waiting for a slot" };
            vec![place.map(|at| format!("#{} in queue", at + 1)), Some(wait.into())]
        }
        DownloadStatus::Paused => {
            let stopping = (!app.can_resume(task)).then(|| "Stopping".into());
            vec![percent(), amount(task), stopping]
        }
        DownloadStatus::Completed => {
            let entry = app.history.entries.iter().rev().find(|e| e.id == task.id);
            let when = entry.and_then(|e| e.completed_at).map(|at| ago(history::now().saturating_sub(at)));
            let shelved = app.dashboard.shelved.contains_key(&task.id).then(|| "In Komga".into());
            vec![when, shelved, synced(app, task)]
        }
        DownloadStatus::Extracting
        | DownloadStatus::Choosing
        | DownloadStatus::LinksSaved
        | DownloadStatus::Failed
        | DownloadStatus::Cancelled => Vec::new(),
    };
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

pub(super) fn synced(app: &App, task: &DownloadTask) -> Option<String> {
    match &task.sync {
        SyncState::None => (app.can_rsync() && task.can_sync()).then(|| "Not synced".into()),
        SyncState::Queued => Some("Waiting to sync".into()),
        SyncState::Syncing => Some("Syncing…".into()),
        SyncState::Synced => Some("Synced".into()),
        SyncState::Failed(why) => Some(format!("Sync failed: {why}")),
    }
}

/// Whether all of it is there, but something is still done to it
fn is_processing(task: &DownloadTask) -> bool {
    task.status == DownloadStatus::Extracting || (task.step.is_some() && Filter::Active.has(task))
}

/// The label of the status, and its color
fn status(task: &DownloadTask) -> (String, Tone) {
    let tone = match task.status {
        _ if is_processing(task) => return (DownloadStatus::Extracting.to_string(), Tone::Processing),
        DownloadStatus::Downloading | DownloadStatus::Extracting => Tone::Running,
        DownloadStatus::Completed => Tone::Good,
        DownloadStatus::Failed => Tone::Bad,
        DownloadStatus::Pending
        | DownloadStatus::Paused
        | DownloadStatus::Choosing
        | DownloadStatus::LinksSaved
        | DownloadStatus::Cancelled => Tone::Waiting,
    };
    (task.status.to_string(), tone)
}

fn with_tip<'a>(content: impl Into<Element<'a, Action>>, tip: &'a str) -> Element<'a, Action> {
    let tip = container(small(tip)).padding([theme::XS, theme::S]).style(theme::elevated);
    tooltip(content, tip, tooltip::Position::Top).into()
}

fn bar<'a>(task: &DownloadTask) -> Option<Element<'a, Action>> {
    let style = match task.status {
        _ if is_processing(task) => theme::processing,
        DownloadStatus::Downloading => theme::progress,
        DownloadStatus::Paused if task.bytes_downloaded > 0 => theme::paused_progress,
        _ => return None,
    };
    Some(progress_bar(0.0..=100.0, task.progress_percent() as f32).girth(4).style(style).into())
}

fn entry<'a>(app: &'a App, task: &'a DownloadTask, narrow: bool) -> Element<'a, Action> {
    let selected = app.dashboard.selected == Some(task.id);
    let (label, tone) = status(task);
    let lesser = theme::on_card(selected);
    let state = state(app, task);
    let mut about = column![
        text(&task.title).size(theme::BODY).font(BOLD).wrapping(text::Wrapping::WordOrGlyph),
        small(facts(task)).style(lesser)
    ]
    .push(bar(task))
    .push((!state.is_empty()).then(|| small(state).style(lesser)))
    .spacing(theme::XS)
    .width(Fill);
    if let Some(error) = &task.error {
        let ink: theme::Ink = match task.status {
            DownloadStatus::Failed => theme::danger,
            // What went not quite as asked, such as a damaged comic in a pack
            DownloadStatus::Completed | DownloadStatus::Downloading => theme::warning,
            _ => lesser,
        };
        about = about.push(small(error).style(ink));
    }
    let pill = container(small(label)).padding(theme::BADGE).style(theme::pill(tone));
    let actions = actions(app, task);
    // Under each other where the title needs the room
    let side: Element<'_, Action> = match narrow {
        false => row![pill, actions].spacing(theme::S).align_y(Center).into(),
        true => column![pill, actions].spacing(theme::S).align_x(iced::Right).into(),
    };
    let content = row![thumb(app, task, 36.0, 54.0), about, side].spacing(theme::M).align_y(Center);
    let select = Action::SelectDownload((!selected).then_some(task.id));
    button(content).padding([theme::S, theme::M]).width(Fill).style(theme::download(selected)).on_press(select).into()
}

/// What can be done with a download. What is rarer is in the inspector.
pub(super) fn actions<'a>(app: &App, task: &DownloadTask) -> Element<'a, Action> {
    let id = task.id;
    let mut all = row![].spacing(theme::S).align_y(Center);
    if task.is_unfinished() {
        let cancel = act("Cancel", Some(Action::Cancel(id)));
        let choose = task.is_choosing().then(|| act("Choose books", Some(Action::ChooseBooks(id))));
        return all.push(choose).push(pause(app, task)).push(cancel).into();
    }
    if app.peekable.contains(&id) {
        all = all.push(act("View pages", Some(Action::Peek(id))));
    }
    if task.is_finished() && task.saved.is_some() {
        all = all.push(act("Show folder", Some(Action::ShowFolder(id))));
    }
    if task.status == DownloadStatus::LinksSaved {
        all = all.push(act("Open page", Some(Action::OpenPage(id))));
    }
    if task.can_retry() {
        all = all.push(act("Retry", app.has_stopped(task).then_some(Action::Retry(id))));
    }
    let remove = act("Remove", app.can_clear(task).then_some(Action::Dismiss(id)));
    all.push(with_tip(remove, "Take it off the list. A finished comic stays.")).into()
}

/// Pauses a download or resumes it, if it is in a state for either
fn pause<'a>(app: &App, task: &DownloadTask) -> Option<button::Button<'a, Action>> {
    if task.is_paused() {
        return Some(act("Resume", app.can_resume(task).then_some(Action::Resume(task.id))));
    }
    task.can_pause().then(|| act("Pause", Some(Action::Pause(task.id))))
}

/// How far one of the steps of a download is
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mark {
    Done,
    Now,
    Todo,
    /// The settings leave it out
    Off,
    Failed,
}

/// The steps of a download in the order they are done
pub fn steps(task: &DownloadTask, komga: bool, syncs: bool) -> Vec<(Mark, String)> {
    let running = Filter::Active.has(task);
    let done = task.is_finished();
    let server = if komga { "Komga server" } else { "server" };
    let sync = match &task.sync {
        SyncState::None if syncs && !done => (Mark::Todo, format!("Syncing to the {server}")),
        SyncState::None => (Mark::Off, format!("Syncing to the {server}")),
        SyncState::Queued => (Mark::Todo, format!("Syncing to the {server}")),
        SyncState::Syncing => (Mark::Now, format!("Syncing to the {server}")),
        SyncState::Synced => (Mark::Done, format!("Synced to the {server}")),
        SyncState::Failed(why) => (Mark::Failed, format!("Syncing to the {server}: {why}")),
    };
    // Of one from an earlier session, only how it ended is known
    if done && task.log.is_empty() {
        return vec![
            (Mark::Done, format!("Downloaded {}", download::size(task.total_bytes))),
            (Mark::Done, "Saved".into()),
            sync,
        ];
    }
    let fetched = done || task.step.is_some() || task.status == DownloadStatus::Extracting;
    let mark = |is_done: bool, is_now: bool| match (is_done, is_now && running) {
        (true, _) => Mark::Done,
        (false, true) => Mark::Now,
        (false, false) => Mark::Todo,
    };
    let probed = fetched || !task.mirrors.is_empty();
    let probing = match task.mirrors.len() {
        0 => "Finding mirrors".to_string(),
        n => format!("Finding mirrors ({n} found)"),
    };
    let fetching = match amount(task) {
        Some(amount) if !fetched => format!("Downloading: {amount} ({}%)", task.progress_percent() as u8),
        _ => "Downloading".into(),
    };
    let step = |step: Step, on: bool| {
        let passed = done || task.step.is_some_and(|now| now > step);
        (if on { mark(passed, task.step == Some(step)) } else { Mark::Off }, step.label().to_string())
    };
    let AppConfig { verify_archives, strip_junk_files, optimize_images, .. } = task.options.config;
    vec![
        (mark(probed, true), probing),
        (mark(fetched, probed), fetching),
        step(Step::Packing, true),
        step(Step::Checking, verify_archives || strip_junk_files || optimize_images),
        step(Step::Tagging, task.options.tag.is_some()),
        step(Step::Moving, true),
        sync,
    ]
}

fn step<'a>((mark, label): (Mark, String)) -> Element<'a, Action> {
    let ink: theme::Ink = match mark {
        Mark::Done | Mark::Now => text::default,
        Mark::Todo | Mark::Off => theme::muted,
        Mark::Failed => theme::danger,
    };
    let sign: Element<'_, Action> = match mark {
        // That of iced's checkboxes, which is always there
        Mark::Done => text('\u{f00c}').font(Font::with_name("Iced-Icons")).size(9).into(),
        Mark::Now => container(space()).width(8).height(8).style(theme::dot).into(),
        Mark::Failed => text("!").size(theme::CAPTION).font(BOLD).into(),
        Mark::Todo | Mark::Off => space().into(),
    };
    let tick = container(sign).center(14).style(theme::step(mark == Mark::Done));
    let label = if mark == Mark::Off { format!("{label} (off)") } else { label };
    row![tick, small(label).style(ink).width(Fill)].spacing(theme::S).align_y(Center).into()
}

fn mirrors(task: &DownloadTask) -> Column<'_, Action> {
    let direct = task.mirrors.iter().filter(|(m, _)| m.source_type == SourceType::Direct);
    let lines = direct.enumerate().map(|(at, (mirror, state))| {
        let state = match state {
            MirrorState::Trying => match task.speed() {
                Some(speed) => per_second(speed),
                None => "In use".into(),
            },
            MirrorState::Succeeded => "Worked".into(),
            MirrorState::Failed(why) => format!("Failed: {why}"),
            MirrorState::Untried | MirrorState::External => "Not tried".into(),
        };
        muted(format!("Mirror {} ({}): {state}", at + 1, mirror.label)).into()
    });
    column(lines).spacing(theme::XS)
}

/// The selected download, `INSPECTOR` wide
fn inspector<'a>(app: &'a App, task: &'a DownloadTask) -> Element<'a, Action> {
    let id = task.id;
    let header = row![muted("Details").size(theme::LABEL).width(Fill), close(Action::SelectDownload(None))].align_y(Center);

    let issue = task.meta.issue.as_ref().map(|issue| format!("Issue #{issue}"));
    let speeds: Vec<f32> = app.dashboard.speeds.get(&id).into_iter().flatten().copied().collect();
    let highest = speeds.iter().copied().fold(0.0, f32::max);
    let chart = (!speeds.is_empty()).then(|| {
        let axis = row![muted("60 s ago").size(theme::CAPTION), space().width(Fill), muted("now").size(theme::CAPTION)];
        let highest = muted(format!("Peak {}", per_second(f64::from(highest)))).size(theme::CAPTION);
        column![highest, sparkline(speeds, SAMPLES, 56.0, theme::accent_color), axis].spacing(theme::XS)
    });
    let about = column![text(&task.title).size(theme::BODY).font(BOLD)]
        .push(issue.map(muted))
        .push(muted(facts(task)))
        .push(app.dashboard.shelved.get(&id).map(|as_what| muted(format!("In Komga: {as_what}"))))
        .push(chart)
        .spacing(theme::XS)
        .width(Fill);
    let preview = row![thumb(app, task, 110.0, 165.0), about].spacing(theme::M);

    let steps = steps(task, app.config.komga().is_some(), app.syncs_itself()).into_iter().map(step);
    let mut body = column![preview, theme::line(), column(steps).spacing(theme::S)].spacing(theme::M);
    if !task.mirrors.is_empty() {
        body = body.push(theme::line()).push(mirrors(task));
    }
    if let Some(saved) = &task.saved {
        body = body.push(muted(config::short(&saved.folder)));
    }
    body = body.push(theme::line()).push(tools(app, task));
    // Below the buttons, which would else move under the mouse
    let checked = app.dashboard.checks.get(&id);
    body = body.push(checked.map(|checked| match checked {
        None => muted("Checking every page…"),
        Some(Ok(fine)) => small(fine).style(theme::success),
        Some(Err(why)) => small(format!("Damaged or missing: {why}")).style(theme::danger),
    }));
    if app.dashboard.log_open {
        body = body.push(log(task));
    }
    let panel = column![header, scrollable(container(body).padding(padding::right(theme::M))).height(Fill)].spacing(theme::M);
    let panel = container(panel).padding(padding::all(theme::M).right(theme::S)).width(Fill).height(Fill).style(theme::bar);
    row![theme::line().width(1).height(Fill), panel].width(Length::Fixed(INSPECTOR)).into()
}

fn tools<'a>(app: &App, task: &DownloadTask) -> Element<'a, Action> {
    let id = task.id;
    let waits = matches!(task.status, DownloadStatus::Pending | DownloadStatus::Paused);
    let moves = [("Download next", Place::First), ("Move up", Place::Earlier), ("Move down", Place::Later)];
    let moves = moves
        .into_iter()
        .filter(|_| waits)
        .map(|(label, place)| act(label, app.can_reorder(id, place).then_some(Action::Reorder(id, place))).into());
    let checking = matches!(app.dashboard.checks.get(&id), Some(None));
    let verify = (app.peekable.contains(&id) && !checking).then_some(Action::Verify(id));
    // That of its partial file, or the one that all have
    let config = &task.options.config;
    let part = task.options.resume.as_ref().and_then(|r| r.part.parent()).map(PathBuf::from);
    let staging = part.unwrap_or_else(|| if config.use_local_staging { config.staging_root() } else { config.output_path() });
    let staging = (!task.is_finished()).then(|| act("Show staging folder", Some(Action::OpenFolder(staging))));
    let check = task.is_finished().then(|| with_tip(act("Check pages", verify), "Read every page of a finished .cbz again"));
    let log = if app.dashboard.log_open { "Hide log" } else { "View log" };
    let log = act(log, Some(Action::ToggleLog));
    row![]
        .push(pause(app, task))
        .extend(moves)
        .push(check)
        .push(staging)
        .push(log)
        .push(act("Open page", Some(Action::OpenPage(id))))
        .spacing(theme::S)
        .wrap()
        .vertical_spacing(theme::S)
        .into()
}

fn log(task: &DownloadTask) -> Element<'_, Action> {
    let Some((start, _)) = task.log.first() else { return muted("Nothing happened to it since baxter started").into() };
    let lines = task.log.iter().map(|(at, line)| {
        let at = muted(format!("+{}", duration(*at - *start))).size(theme::CAPTION).width(58);
        row![at, small(line).size(theme::CAPTION).width(Fill)].spacing(theme::S).into()
    });
    container(column(lines).spacing(theme::XS)).padding(theme::S).width(Fill).style(theme::inset).into()
}

fn status_bar(app: &App, narrow: bool) -> Element<'_, Action> {
    let network = format!("{} · {} since the start", per_second(app.pace().0), download::size(app.dashboard.received));
    let free = app.dashboard.free.map_or_else(|| "Free space not known".into(), |free| format!("{} free", download::size(free)));
    let disk = match app.config.use_local_staging {
        _ if narrow => free,
        true => format!("{free} · Staging in {}", config::short(&app.config.staging_root())),
        false => format!("{free} · Staging in the download directory"),
    };
    let disk = container(muted(disk).wrapping(text::Wrapping::None)).width(Fill).clip(true);
    container(row![disk, muted(network)].spacing(theme::M)).padding([theme::XS, theme::XL]).width(Fill).style(theme::bar).into()
}
