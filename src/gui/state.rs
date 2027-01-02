//! What the GUI knows, and how it changes.

use super::browse::{Browse, DOUBLE_CLICK};
use super::dashboard::{Dashboard, Filter, Order, Place};
use super::detail::Detail;
use super::downloads::{Active, Found, Recovery, SHUTDOWN_TIMEOUT};
use super::keys::Shortcut;
use super::marquee::Drag;
use super::peek::{self, Fit, Turn, Viewer, Zoom};
use super::settings::{Edit, Field, Folders, Section, SettingsForm};
use super::storage::{Item, Storage};
use super::theme;
use crate::archive::Extractor;
use crate::comicvine::ComicVine;
use crate::config::{AppConfig, ViewMode};
use crate::covers::Covers;
use crate::download::{DownloadEvent, DownloadTask, SpeedLimit};
use crate::history::History;
use crate::info::VineAnswer;
use crate::komga;
use crate::notify::{self, Notice};
use crate::ownership::{Ledger, Library, Owned};
use crate::peek::Peek;
use crate::process;
use crate::scraper::{Batch, ComicDetails, FeedSource};
use crate::sort::SortBy;
use crate::storage::Usage;
use anyhow::Result;
use iced::keyboard::Modifiers;
use iced::theme::Mode;
use iced::widget::image;
use iced::{Point, Task, Theme, system, task, window};
use reqwest::Client;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use tokio::task::spawn_blocking;

/// Covers kept in memory, at about 2 MB each, before those not shown are dropped
const MAX_COVERS: usize = 150;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum View {
    Browse,
    Downloads,
    Settings,
}

/// What the user does
#[derive(Debug, Clone)]
pub enum Action {
    Show(View),
    DismissError,
    /// Load the first page of a feed
    Feed(FeedSource),
    Query(String),
    Search,
    /// The text of the filter at this index
    Filter(usize, String),
    ApplyFilters,
    ClearFilters,
    ToggleFilters,
    /// Open or close the list of the downloads below the results
    ToggleActivity,
    Sort(SortBy),
    ViewAs(ViewMode),
    /// The results show from `y` on, `height` of all their `content`, in pixels
    Scrolled {
        y: f32,
        height: f32,
        content: f32,
        /// How many comics are beside each other, and how far a row is below the one above it
        columns: usize,
        pitch: f32,
    },
    PreviousPage,
    NextPage,
    /// Open the comic at this index
    Open(usize),
    /// Open the comic at this index beside the results, or select as the modifiers say
    Click(usize),
    /// Tick the box of the comic at this index, or take the tick away
    Check(usize),
    /// A click where no comic is
    ClickGap,
    /// Select with a box
    Drag(Drag),
    /// A right click there in the window, on the comic at this index or on none
    OpenMenu {
        at: Point,
        on: Option<usize>,
    },
    CloseMenu,
    /// What can be done with the comic whose page is at this address: with the page, or its downloads
    OpenComicPage(String),
    CopyLink(String),
    ShowComicFolder(String),
    PauseComic(String),
    ResumeComic(String),
    SelectAll,
    ClearSelection,
    /// Download the selected comics without opening them
    QueueSelected,
    CloseDetail,
    RetryDetails,
    Tick(usize),
    TickAll,
    Download,
    Cancel(u64),
    Pause(u64),
    Resume(u64),
    PauseAll,
    ResumeAll,
    Retry(u64),
    /// Take an ended download off the list
    Dismiss(u64),
    ClearFinished,
    /// Try all that failed again
    RetryFailed,
    /// Show this download beside the list, or none
    SelectDownload(Option<u64>),
    TogglePause(u64),
    /// Change when a waiting download has its turn
    Reorder(u64, Place),
    ShowDownloads(Filter),
    FindDownloads(String),
    OrderDownloads(Order),
    /// In KiB per second; 0 is no limit
    LimitSpeed(u64),
    /// Check the pages of this finished download again
    Verify(u64),
    /// Show what happened to the selected download, or hide it
    ToggleLog,
    /// Ask Komga anew what it has and what was read
    RefreshKomga,
    /// Pick from the books that this download found on its page
    ChooseBooks(u64),
    /// Open the page of this download in the browser
    OpenPage(u64),
    /// Show where this download is in the file manager
    ShowFolder(u64),
    Sync,
    /// Look at the pages of this download
    Peek(u64),
    /// Switch to the file at this index
    PeekFile(usize),
    ClosePeek,
    Turn(Turn),
    Fit(Fit),
    Zoom(Zoom),
    Settings(Edit),
    /// Show another part of the settings
    Section(Section),
    /// Show a folder that a setting names, or the one of the settings
    OpenFolder(PathBuf),
    /// Answers to whether to close while something still runs
    KeepOpen,
    CloseAnyway,
    DontAskAgain(bool),
}

/// What reaches the app: from the user, the system or background work
pub enum Message {
    Action(Action),
    Shortcut(Shortcut),
    /// Those that are held now
    Modifiers(Modifiers),
    Feed {
        id: u64,
        result: Result<Batch>,
    },
    Cover {
        url: String,
        result: Result<image::Handle>,
    },
    Details {
        id: u64,
        result: Result<ComicDetails>,
    },
    Vine {
        id: u64,
        result: Result<VineAnswer>,
    },
    Komga {
        id: u64,
        result: Result<Library, String>,
    },
    Download {
        id: u64,
        event: DownloadEvent,
    },
    Synced {
        id: u64,
        result: Result<(), String>,
    },
    /// The staging directories are clean, and this is there of the downloads of earlier sessions
    Recovered(Vec<Found>),
    /// What is wrong with the folders that were typed in the settings when this was asked
    Folders {
        asked: u64,
        wrong: Vec<(Field, String)>,
    },
    /// Whether a page or folder could be opened
    Opened(Result<(), String>),
    /// Time to note how fast the downloads are
    Sample,
    /// The small cover of a download
    Thumb {
        url: String,
        result: Result<image::Handle>,
    },
    /// What a check of the pages of this download found
    Verified {
        id: u64,
        result: Result<String, String>,
    },
    /// How many bytes are free where comics are saved, if that is known
    Free(Option<u64>),
    /// The downloads that have pages to look at
    Peekable(HashSet<u64>),
    /// Which files of the download are there, for the viewer
    PeekFound {
        id: u64,
        result: Result<Vec<PathBuf>>,
    },
    PeekOpened {
        id: u64,
        result: Result<Peek>,
    },
    /// The first pages of this download, small, for the open comic
    Strip {
        download: u64,
        pages: Vec<image::Handle>,
    },
    PeekPage {
        id: u64,
        index: usize,
        page: peek::Page,
    },
    /// What the desktop now prefers
    SystemTheme(Mode),
    /// The window is on a screen that may have another scale
    Rescaled(window::Id),
    /// The scale it has
    Scale(f32),
    /// The note with this id was up long enough
    SettingsNoteOver(u64),
    /// The same for the one that a link was copied
    CopiedNoteOver(u64),
    /// How much there is of something stored
    Measured {
        item: Item,
        id: u64,
        usage: Usage,
    },
    /// What was deleted of it
    Cleared {
        item: Item,
        result: Result<Usage, String>,
    },
    /// How many bytes were deleted of everything, or what could not be
    ClearedAll(Result<u64, String>),
    /// The window is to be closed, which the user may have to confirm
    RequestQuit,
    /// Close without asking
    Close,
    ShutdownTimeout,
}

pub enum Cover {
    /// Dropping it stops the fetch
    Loading {
        _task: task::Handle,
    },
    Ready(image::Handle),
    Failed,
}

/// What the app starts from
#[derive(Clone)]
pub struct Setup {
    pub config: AppConfig,
    /// The file that `config` is saved to
    pub config_path: Option<PathBuf>,
    pub client: Client,
    /// Whether it is used is up to `config`
    pub vine: ComicVine,
    pub covers: Covers,
    /// The file to record the downloads in; None records nothing
    pub history: Option<PathBuf>,
    /// Why the settings could not be read, shown until some are saved. `config` is then the defaults.
    pub warning: Option<String>,
}

pub struct App {
    /// As saved
    pub config: AppConfig,
    pub config_path: Option<PathBuf>,
    /// The settings as they are being edited
    pub settings: SettingsForm,
    /// The part of them that is shown
    pub section: Section,
    pub folders: Folders,
    pub storage: Storage,
    /// What the desktop prefers, as far as it is known
    pub system: Mode,
    /// How many pixels of the screen one of the layout is
    pub scale: f32,
    pub client: Client,
    /// What `vine` is made from
    pub comicvine: ComicVine,
    /// Set if ComicVine is enabled and has a key
    pub vine: Option<ComicVine>,
    pub extractor: Option<Extractor>,
    /// Whether it was installed at the start
    pub has_rsync: bool,
    pub view: View,
    /// The keys that are held, as clicks do not tell
    pub modifiers: Modifiers,
    pub browse: Browse,
    /// Whether Browse shows the downloads below the results
    pub activity: bool,
    pub detail: Option<Detail>,
    /// What the pages of opened comics said in this session, by their addresses, until a refresh
    pub pages: HashMap<String, ComicDetails>,
    /// The same of ComicVine, by address and title, as it is asked about both
    pub vine_answers: HashMap<(String, String), VineAnswer>,
    pub peek: Option<Viewer>,
    pub error: Option<String>,
    /// Why the settings are the defaults, until some are saved
    pub config_warning: Option<String>,

    pub covers: Covers,
    /// Decoded, by URL
    images: HashMap<String, Cover>,

    pub dashboard: Dashboard,
    pub downloads: Vec<DownloadTask>,
    /// Shared by all downloads
    pub speed_limit: Arc<SpeedLimit>,
    /// [`AppConfig::segments`], also for downloads that run
    pub segments: Arc<AtomicUsize>,
    pub active: Vec<Active>,
    /// Set until the downloads of earlier sessions can go on
    pub recovery: Option<Recovery>,
    /// The one rsync that is running; the others wait as `Queued`
    pub syncing: Option<task::Handle>,
    pub history: History,
    /// The listed downloads that have pages to look at
    pub peekable: HashSet<u64>,
    /// `peekable` may be out of date
    pub files_changed: bool,
    /// It is being looked at
    pub looking: bool,
    pub batch: notify::Batch,
    /// Still to be sent
    pub notices: Vec<Notice>,

    library: Library,
    /// Only the answer to the last request counts
    pub komga_request: u64,
    /// Something was synced since it was last asked
    komga_dirty: bool,
    ledger: Ledger,
    pub komga_note: Option<String>,

    /// The last id given to a request or download
    pub last_id: u64,
    /// Set while the user is asked whether to close: whether "Don't ask again" is ticked
    pub quitting: Option<bool>,
    /// The window closes once the downloads have stopped
    pub closing: bool,
}

impl App {
    /// Goes on with the recorded downloads
    pub fn new(setup: Setup) -> (Self, Task<Message>) {
        let Setup { config, config_path, client, vine, covers, history, warning } = setup;
        let (history, unread) = history.map(History::load).unwrap_or_default();

        let has_settings = warning.is_none();
        let mut app = Self {
            vine: vine.enabled(&config),
            comicvine: vine,
            settings: SettingsForm::new(&config),
            section: Section::Downloads,
            folders: Folders::default(),
            storage: Storage::default(),
            config_path,
            system: Mode::None,
            scale: 1.0,
            extractor: Extractor::find(),
            has_rsync: process::find("rsync").is_some(),
            view: View::Browse,
            modifiers: Modifiers::empty(),
            browse: Browse::new(&config),
            activity: false,
            detail: None,
            pages: HashMap::new(),
            vine_answers: HashMap::new(),
            peek: None,
            error: unread,
            config_warning: warning,
            covers,
            images: HashMap::new(),
            dashboard: Dashboard::default(),
            downloads: Vec::new(),
            speed_limit: Arc::default(),
            segments: Arc::default(),
            active: Vec::new(),
            recovery: None,
            syncing: None,
            last_id: history.last_id(),
            ledger: Ledger::new(&history.entries),
            history,
            peekable: HashSet::new(),
            files_changed: false,
            looking: false,
            batch: notify::Batch::default(),
            notices: Vec::new(),
            library: Library::default(),
            komga_request: 0,
            komga_dirty: false,
            komga_note: None,
            quitting: None,
            closing: false,
            config,
            client,
        };
        app.speed_limit.set(app.config.speed_limit());
        app.segments.store(app.config.segments(), Ordering::Relaxed);
        app.recover_downloads(has_settings);
        let feed = app.open_feed(FeedSource::Latest);
        let system = system::theme().map(Message::SystemTheme);
        // Off this thread, or no window would open while the drive of a directory does not answer
        let look = app.look_at_earlier();
        let recovered = Task::future(async move { Message::Recovered(spawn_blocking(look).await.unwrap_or_default()) });
        let tasks = [feed, app.list_komga(), system, app.find_peekable(), recovered];
        (app, Task::batch(tasks))
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        if self.closing {
            return self.update_closing(message);
        }
        let task = self.handle(message);
        if !self.is_busy() {
            // Nothing is left to ask about
            self.quitting = None;
        }
        // What is listed may have changed
        let thumbs = if self.files_changed && self.view == View::Downloads { self.load_thumbs() } else { Task::none() };
        let look = self.find_peekable();
        let notices = self.take_notices().into_iter();
        // Nothing to do if there is no notifier
        let notices = notices.map(|notice| Task::future(async move { notify::run(notify::desktop(&notice)).await }).discard());
        Task::batch([task, thumbs, look].into_iter().chain(notices))
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Action(action) => self.act(action),
            Message::Shortcut(shortcut) => self.shortcut(shortcut),
            Message::Modifiers(modifiers) => {
                self.modifiers = modifiers;
                Task::none()
            }
            Message::Feed { id, result } => self.show_feed(id, result),
            Message::Cover { url, result } => {
                self.images.insert(url, result.map_or(Cover::Failed, Cover::Ready));
                Task::none()
            }
            Message::Details { id, result } => self.show_details(id, result),
            Message::Vine { id, result } => {
                self.show_vine(id, result);
                Task::none()
            }
            Message::Komga { id, .. } if id != self.komga_request => Task::none(),
            Message::Komga { result, .. } => {
                self.komga_note = result.as_ref().err().map(|why| format!("{why}; badges show the history only"));
                self.library = result.unwrap_or_default();
                self.mark_owned();
                Task::none()
            }
            Message::Download { id, event } => self.download_event(id, event),
            Message::Synced { id, result } => {
                self.komga_dirty |= result.is_ok();
                self.finish_sync(id, result);
                let next = self.start_sync();
                // Once after the last one, as it lists all there is
                let list = if self.komga_dirty && self.syncing.is_none() { self.list_komga() } else { Task::none() };
                Task::batch([next, list])
            }
            Message::Recovered(found) => self.recovered(found),
            Message::Folders { asked, wrong } => self.looked_at_folders(asked, wrong),
            Message::Opened(result) => {
                if let Err(why) = result {
                    self.error = Some(why);
                }
                Task::none()
            }
            Message::Sample => self.sample(),
            Message::Thumb { url, result } => {
                self.dashboard.thumbs.insert(url, result.map_or(Cover::Failed, Cover::Ready));
                Task::none()
            }
            Message::Verified { id, result } => {
                self.dashboard.checks.insert(id, Some(result));
                Task::none()
            }
            Message::Free(free) => {
                (self.dashboard.free, self.dashboard.asking) = (free, false);
                Task::none()
            }
            Message::Peekable(found) => {
                self.found_peekable(found);
                self.load_strip()
            }
            Message::Strip { download, pages } => {
                if let Some(strip) = self.detail.as_mut().and_then(|d| d.strip.as_mut()).filter(|s| s.download == download) {
                    strip.pages = Some(pages);
                }
                Task::none()
            }
            Message::PeekFound { id, result } => self.peek_found(id, result),
            Message::PeekOpened { id, result } => self.peek_opened(id, result),
            Message::PeekPage { id, index, page } => self.peek_page(id, index, page),
            Message::SystemTheme(mode) => {
                self.system = mode;
                Task::none()
            }
            Message::Rescaled(id) => window::scale_factor(id).map(Message::Scale),
            Message::Scale(scale) => {
                self.scale = scale;
                Task::none()
            }
            Message::SettingsNoteOver(id) => {
                self.settings.end_note(id);
                Task::none()
            }
            Message::CopiedNoteOver(id) => {
                self.browse.copied.take_if(|copied| *copied == id);
                Task::none()
            }
            Message::Measured { item, id, usage } => {
                self.measured(item, id, usage);
                Task::none()
            }
            Message::Cleared { item, result } => self.cleared(item, result),
            Message::ClearedAll(result) => self.cleared_all(result),
            Message::RequestQuit => self.request_quit(),
            Message::Close => self.close(),
            Message::ShutdownTimeout => Task::none(),
        }
    }

    pub fn act(&mut self, action: Action) -> Task<Message> {
        if self.is_second_click(&action) {
            return Task::none();
        }
        // Beside the results, a download does not close the comic
        let closes = match action {
            Action::CloseDetail | Action::KeepOpen => true,
            Action::Download => self.dialog().is_some(),
            _ => false,
        };
        if closes {
            self.browse.uncovered = Some(Instant::now());
        }
        // Whatever is done, it was picked from the menu or beside it
        self.browse.menu = None;
        match action {
            Action::Show(view) => {
                self.settings.leave();
                self.storage.asking = None;
                // By a shortcut, they may still cover the view
                self.peek = None;
                if (self.view, view) != (View::Browse, View::Browse) {
                    self.detail = None;
                }
                self.view = view;
                if view != View::Downloads {
                    self.dashboard.thumbs.clear();
                }
                return match view {
                    View::Browse => self.browse.scroll_back(),
                    View::Downloads => {
                        // Files may have been moved since
                        self.files_changed = true;
                        self.look_at_disk()
                    }
                    View::Settings => Task::batch([self.measure_storage(), self.look_at_folders()]),
                };
            }
            Action::DismissError => self.error = None,
            Action::Feed(feed) => return self.open_feed(feed),
            Action::Query(query) => self.browse.query = query,
            Action::Search => return self.search(),
            Action::Filter(index, value) => self.browse.type_filter(index, value),
            Action::ApplyFilters => {
                // A refresh, after which the pages may have changed too
                self.pages.clear();
                return self.apply_filters();
            }
            Action::ClearFilters => {
                self.browse.typed = Default::default();
                self.reset_sort();
                return self.apply_filters();
            }
            Action::ToggleFilters => self.browse.filters_open = !self.browse.filters_open,
            Action::ToggleActivity => self.activity = !self.activity,
            Action::Sort(sort) => return self.sort_by(sort),
            Action::ViewAs(view) => return self.set_view(view),
            Action::Scrolled { y, height, content, columns, pitch } => {
                return self.scrolled(y, height, content, (columns, pitch));
            }
            Action::PreviousPage => return self.previous_page(),
            Action::NextPage => return self.next_page(),
            Action::Open(index) => return self.open_comic(index),
            Action::Click(index) => return self.click_comic(index),
            Action::Check(index) => self.check_comic(index),
            Action::ClickGap => self.click_gap(),
            Action::Drag(drag) => self.drag(drag),
            Action::OpenMenu { at, on } => self.open_menu(at, on),
            Action::CloseMenu => {}
            Action::OpenComicPage(url) => return self.open_comic_page(url),
            Action::CopyLink(url) => return self.copy_link(url),
            Action::ShowComicFolder(url) => return self.show_comic_folder(&url),
            Action::PauseComic(url) => self.pause(|t| t.url == url),
            Action::ResumeComic(url) => return self.resume(|t| t.url == url),
            Action::SelectAll => self.browse.select_all(),
            Action::ClearSelection => self.browse.selection.clear(),
            Action::QueueSelected => return self.queue_selected(),
            Action::CloseDetail => self.detail = None,
            Action::RetryDetails => return self.fetch_details(),
            Action::Tick(index) => {
                let tick = self.detail.as_mut().and_then(|d| d.picker.as_mut()?.ticked.get_mut(index));
                if let Some(tick) = tick {
                    *tick = !*tick;
                }
            }
            Action::TickAll => {
                if let Some(picker) = self.detail.as_mut().and_then(|d| d.picker.as_mut()) {
                    picker.toggle_all();
                }
            }
            Action::Download => return self.download(),
            Action::Cancel(id) => self.cancel(id),
            Action::Pause(id) => self.pause(|t| t.id == id),
            Action::PauseAll => self.pause(|_| true),
            Action::Resume(id) => return self.resume(|t| t.id == id),
            Action::ResumeAll => return self.resume(|_| true),
            Action::Retry(id) => return self.retry(id),
            Action::Dismiss(id) => self.clear(|t| t.id == id),
            Action::ClearFinished => self.clear(DownloadTask::is_finished),
            Action::RetryFailed => return self.retry_failed(),
            Action::SelectDownload(id) => {
                self.dashboard.selected = id;
                return self.load_thumbs();
            }
            Action::TogglePause(id) => return self.toggle_pause(id),
            Action::Reorder(id, place) => self.reorder(id, place),
            Action::ShowDownloads(filter) => {
                self.dashboard.filter = filter;
                return self.load_thumbs();
            }
            Action::FindDownloads(query) => {
                self.dashboard.query = query;
                return self.load_thumbs();
            }
            Action::OrderDownloads(order) => {
                self.dashboard.order = order;
                return self.load_thumbs();
            }
            Action::LimitSpeed(kib) => return self.save_speed_limit(kib),
            Action::Verify(id) => return self.verify(id),
            Action::ToggleLog => self.dashboard.log_open = !self.dashboard.log_open,
            Action::RefreshKomga => return self.list_komga(),
            Action::ChooseBooks(id) => return self.choose_books(id),
            Action::OpenPage(id) => return self.open_page(id),
            Action::ShowFolder(id) => return self.show_folder(id),
            Action::Sync => {
                self.queue_syncs();
                return self.start_sync();
            }
            Action::Peek(id) => return self.open_peek(id),
            Action::PeekFile(file) => return self.peek_file(file),
            Action::ClosePeek => self.peek = None,
            Action::Turn(turn) => return self.turn(turn),
            Action::Fit(fit) => self.fit(fit),
            Action::Zoom(zoom) => self.zoom(zoom),
            Action::Settings(edit) => {
                let task = self.edit_settings(edit);
                return Task::batch([task, self.limit_grid()]);
            }
            Action::Section(section) => return self.show_section(section),
            Action::OpenFolder(folder) => {
                return Task::future(async move { Message::Opened(process::open_folder(folder).await) });
            }
            Action::KeepOpen => self.quitting = None,
            Action::CloseAnyway => return self.close_anyway(),
            Action::DontAskAgain(tick) => self.quitting = self.quitting.map(|_| tick),
        }
        Task::none()
    }

    /// Whether this may be the second click of a double click whose first one opened or closed
    /// something, so that it hits what was not there before
    fn is_second_click(&self, action: &Action) -> bool {
        use Action::{
            Check, Click, CloseDetail, CopyLink, Download, OpenComicPage, PauseComic, Peek, QueueSelected, ResumeComic,
            ShowComicFolder,
        };
        let just = |at: Option<Instant>| at.is_some_and(|at| at.elapsed() < DOUBLE_CLICK);
        match action {
            Click(_) | Check(_) | QueueSelected => just(self.browse.uncovered) || just(self.browse.opened),
            CloseDetail | CopyLink(_) | Download | OpenComicPage(_) | PauseComic(_) | Peek(_) | ResumeComic(_)
            | ShowComicFolder(_) => just(self.browse.opened),
            _ => false,
        }
    }

    /// The open comic, if it covers the view. In Browse, it is beside the results.
    pub fn dialog(&self) -> Option<&Detail> {
        self.detail.as_ref().filter(|_| self.view != View::Browse)
    }

    /// The colors to draw with: those picked in the settings, even if not saved yet
    pub fn theme(&self) -> Theme {
        theme::theme(theme::resolve(self.settings.theme(), self.system))
    }

    pub fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    /// Write the state of the downloads to the history. Called on every change of
    /// state, not of progress. Those `cleared` stay there, but are not listed again.
    pub fn record(&mut self, cleared: &[u64]) {
        if let Err(e) = self.history.record(&self.downloads, cleared) {
            self.error = Some(format!("Cannot save the download history: {e}"));
        }
        self.ledger = Ledger::new(&self.history.entries);
        self.mark_owned();
        self.files_changed = true;
    }

    /// Which book of the Komga library this is
    pub fn in_komga(&self, title: &str) -> Option<Owned> {
        self.library.find(title)
    }

    /// Komga says before the history
    pub fn owned(&self, title: &str, url: &str) -> Option<Owned> {
        self.library.find(title).or_else(|| self.ledger.find(title, url))
    }

    fn list_komga(&mut self) -> Task<Message> {
        self.komga_dirty = false;
        let Some((url, key)) = self.config.komga() else { return Task::none() };
        let id = self.next_id();
        self.komga_request = id;
        Task::perform(async move { komga::fetch(&url, &key).await }, move |result| Message::Komga { id, result })
    }

    /// Go on with `config` in place of the settings so far. Downloads that are queued or
    /// running keep those they were queued with.
    pub fn reload(&mut self, config: AppConfig) -> Task<Message> {
        let old = std::mem::replace(&mut self.config, config);
        self.vine = self.comicvine.enabled(&self.config);
        self.speed_limit.set(self.config.speed_limit());
        self.segments.store(self.config.segments(), Ordering::Relaxed);
        if self.config.max_cover_cache_mb != old.max_cover_cache_mb {
            self.covers.limit_disk(self.config.cover_cache_bytes());
        }
        let mut tasks = vec![self.reload_browse(&old)];
        if self.config.komga() != old.komga() {
            // Neither what the old server has, nor an answer of it still on its way
            (self.library, self.komga_note, self.komga_request) = (Library::default(), None, 0);
            self.mark_owned();
            tasks.push(self.list_komga());
        }
        // More may run at once now
        tasks.push(self.start_downloads());
        Task::batch(tasks)
    }

    pub fn cover(&self, url: &str) -> Option<&Cover> {
        self.images.get(url)
    }

    /// Load the covers near the screen and of the open comic, unless they are there.
    /// Those still on their way for others are given up.
    pub fn load_covers(&mut self) -> Task<Message> {
        let detail = self.detail.iter().filter_map(|d| d.cover_url());
        let wanted: Vec<String> = self.browse.covers().chain(detail).map(String::from).collect();
        let full = self.images.len() > MAX_COVERS;
        self.images.retain(|url, cover| match cover {
            Cover::Ready(_) => !full || wanted.contains(url),
            // Tried again once it is back on screen, not on every step of scrolling
            Cover::Loading { .. } | Cover::Failed => wanted.contains(url),
        });
        let mut tasks = Vec::new();
        for url in wanted {
            if self.images.contains_key(&url) {
                continue;
            }
            let (covers, key) = (self.covers.clone(), url.clone());
            let load = async move {
                let result = covers.load(&url).await.map(|cover| {
                    let pixels = cover.into_rgba8();
                    image::Handle::from_rgba(pixels.width(), pixels.height(), pixels.into_raw())
                });
                Message::Cover { url, result }
            };
            let (task, handle) = Task::future(load).abortable();
            self.images.insert(key, Cover::Loading { _task: handle.abort_on_drop() });
            tasks.push(task);
        }
        Task::batch(tasks)
    }

    /// Stop everything in the background. The window closes when the last download
    /// has ended, or after a while.
    pub fn close(&mut self) -> Task<Message> {
        self.save_unchecked();
        self.closing = true;
        self.browse.loading = None;
        self.peek = None;
        self.images.clear();
        // Kills the rsync
        if let Some(sync) = self.syncing.take() {
            sync.abort();
        }
        self.stop_downloads();
        if self.active.is_empty() {
            return iced::exit();
        }
        Task::perform(tokio::time::sleep(SHUTDOWN_TIMEOUT), |()| Message::ShutdownTimeout)
    }

    /// Only what the downloads still report counts, such as one saved in the meantime
    fn update_closing(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Download { id, event } => {
                self.last_download_event(id, event);
                if self.active.is_empty() { iced::exit() } else { Task::none() }
            }
            Message::Synced { id, result } => {
                self.finish_sync(id, result);
                Task::none()
            }
            // Not `iced::exit`, which waits for a copy to a drive that may never answer. What was
            // downloaded is still in staging, and the history knows of it.
            Message::ShutdownTimeout => std::process::exit(0),
            _ => Task::none(),
        }
    }
}
