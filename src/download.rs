use crate::archive::{self, Extractor, Rules};
use crate::comicinfo;
use crate::comicvine::{self, ComicVine, ComicVineMatch, Confidence, ParsedTitle};
use crate::config::{self, AppConfig};
use crate::container;
use crate::history::{Entry, Metadata, State};
use crate::naming::{self, has_extension, safe_filename};
use crate::postprocess;
use crate::rsync::SyncState;
use crate::scraper::{self, DownloadGroup, DownloadMirror, SourceType};
use crate::segmented::{self, Sidecar, Transfer, Tuning, Validators};
use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::{
    Client, Response, StatusCode, Url,
    header::{ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_ENCODING, CONTENT_RANGE, CONTENT_TYPE, RANGE, REFERER},
};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

const USER_AGENT: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest wait for the next piece of data
const READ_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const SITE_REFERER: &str = "https://getcomics.org/";
const COMIC_EXTENSIONS: [&str; 6] = ["cb7", "cbr", "cbz", "pdf", "zip", "rar"];
/// How many leading bytes are kept to detect HTML
pub(crate) const SNIFF_LEN: usize = 512;
/// Each report draws the window anew
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// Progress is reported this often while nothing comes in, so that a stall shows
pub(crate) const IDLE_INTERVAL: Duration = Duration::from_secs(1);
/// How much may be written before it is made sure that it is on disk
const SYNC_STEP: u64 = if cfg!(test) { 1 } else { 8 * 1024 * 1024 };
/// How fast old data stops to count for the speed: after this long, by 63%
const RATE_WINDOW: f64 = 4.0;
/// How long data has to flow before the speed says anything
const RATE_WARM_UP: Duration = Duration::from_secs(2);
/// Without data for this long, a download has no speed
const STALLED: Duration = Duration::from_secs(3);
/// How many lines the log of a download has at most
const MAX_LOG: usize = 100;
/// A longer time left is no estimate
const MAX_ETA: f64 = 24.0 * 60.0 * 60.0;

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadStatus {
    Pending,
    /// The user stopped it for now, and it keeps its partial file
    Paused,
    /// The page has several books, and none was chosen yet
    Choosing,
    Downloading,
    /// Unpacking, verifying or optimizing
    Extracting,
    Completed,
    /// No mirror could be downloaded, but links for a browser were saved
    LinksSaved,
    Failed,
    Cancelled,
}

impl std::fmt::Display for DownloadStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DownloadStatus::Pending => write!(f, "Queued"),
            DownloadStatus::Paused => write!(f, "Paused"),
            DownloadStatus::Choosing => write!(f, "Choose books"),
            DownloadStatus::Downloading => write!(f, "Downloading"),
            DownloadStatus::Extracting => write!(f, "Processing"),
            DownloadStatus::Completed => write!(f, "Completed"),
            DownloadStatus::LinksSaved => write!(f, "Saved links"),
            DownloadStatus::Failed => write!(f, "Failed"),
            DownloadStatus::Cancelled => write!(f, "Cancelled"),
        }
    }
}

/// What is done to a download once all of it is there, in this order. Not every download
/// needs all of them.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub enum Step {
    /// Unpacking or converting it to a `.cbz`
    Packing,
    /// Stripping junk, making pages smaller and checking them
    Checking,
    /// Writing `ComicInfo.xml`
    Tagging,
    /// Out of staging, to where it is to be
    Moving,
}

impl Step {
    pub fn label(self) -> &'static str {
        match self {
            Self::Packing => "Preparing the archive",
            Self::Checking => "Checking the pages",
            Self::Tagging => "Writing ComicInfo.xml",
            Self::Moving => "Moving it to its folder",
        }
    }
}

/// How much all downloads that share it may take in, together
#[derive(Debug, Default)]
pub struct SpeedLimit {
    /// In bytes per second; 0 is no limit
    rate: AtomicU64,
    /// When what was taken in so far is paid off
    free: Mutex<Option<Instant>>,
}

impl SpeedLimit {
    /// Also for downloads that run
    pub fn set(&self, rate: u64) {
        self.rate.store(rate, Ordering::Relaxed);
        *self.free.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// How long to wait after `bytes` came in `now`
    pub(crate) fn take(&self, bytes: usize, now: Instant) -> Duration {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return Duration::ZERO;
        }
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        let until = free.map_or(now, |free| free.max(now)) + Duration::from_secs_f64(bytes as f64 / rate as f64);
        *free = Some(until);
        until - now
    }
}

/// The settings a download was queued with; later changes do not reach it
#[derive(Debug, Clone, Default)]
pub struct DownloadOptions {
    pub config: AppConfig,
    pub extractor: Option<Extractor>,
    /// Set when `ComicInfo.xml` is to be added
    pub tag: Option<Lookup>,
    /// Set when the series folder is to be looked up
    pub series: Option<Lookup>,
    /// The folder under the output directory, over the default; empty is that
    /// directory itself
    pub folder: Option<String>,
    /// The title of the [`DownloadGroup`] to download, on a page with several
    pub book: Option<String>,
    /// The partial file of the download, to go on with
    pub resume: Option<Resume>,
    /// Whether it can be tried again later: it then keeps its partial file when the
    /// network fails.
    pub resumable: bool,
    /// Set when the app quits or the user pauses it: a cancelled download then leaves its
    /// partial file
    pub keep_partial: Arc<AtomicBool>,
    pub limit: Arc<SpeedLimit>,
    /// How many connections each file may have, also while it downloads; 0 is what `config` says
    pub segments: Arc<AtomicUsize>,
    pub tuning: Tuning,
}

impl DownloadOptions {
    /// For the comic at `url`, to be saved under `output_dir`; a given `folder` is
    /// used instead of looking one up
    pub fn new(
        settings: &AppConfig,
        vine: Option<ComicVine>,
        extractor: Option<Extractor>,
        url: &str,
        output_dir: String,
        folder: Option<String>,
    ) -> Self {
        let config = AppConfig { output_dir, ..settings.clone() };
        let lookup = vine.map(|vine| Lookup::new(vine, url));
        let tag = lookup.clone().filter(|_| config.embed_comicinfo_xml);
        // Only under the download root: a folder typed by the user is left as it is
        let at_root = folder.is_none() && config.output_path() == settings.output_path();
        let series = lookup.filter(|_| at_root && config.organize_series_folders);
        Self { config, extractor, tag, series, folder, ..Self::default() }
    }

    /// How many connections a file may have by now
    fn connections(&self) -> usize {
        match self.segments.load(Ordering::Relaxed) {
            0 => self.config.segments(),
            n => n,
        }
    }
}

/// A partial file and where its bytes came from
#[derive(Debug, Clone, PartialEq)]
pub struct Resume {
    pub part: PathBuf,
    pub url: String,
    /// The size of the whole file, 0 if the server did not say
    pub total: u64,
}

impl Resume {
    /// Whether `part` is in a staging directory, or None if it is nowhere this
    /// app would have put it: the path is from a file, and gets deleted
    fn staged(&self, config: &AppConfig) -> Option<bool> {
        let dir = self.part.parent()?;
        if self.part.extension()? != "part" {
            None
        } else if dir == config.output_path() {
            // Loose there, as earlier versions left it without local staging
            Some(false)
        } else {
            let own = dir.file_name()?.to_str()?.starts_with("baxter-");
            let root = dir.parent()?;
            (own && (root == config.staging_root() || root == config.output_path())).then_some(true)
        }
    }

    /// How many bytes of the file are there, or None without the partial file
    pub fn there(&self) -> Option<u64> {
        let length = self.part.metadata().ok()?.len();
        Some(Sidecar::load(&self.part).map_or(length, |noted| noted.map_or(0, |noted| noted.there())))
    }

    /// Whether a download with these settings can go on with it
    pub fn fits(&self, config: &AppConfig) -> bool {
        self.staged(config).is_some() && self.part.is_file()
    }

    /// For a later session: if other directories are used by now, `config` gets the staging
    /// directory that the partial file is in. None if there is no going on with it there.
    pub fn recover(self, config: &mut AppConfig) -> Option<Self> {
        if self.fits(config) {
            return Some(self);
        }
        let dir = self.part.parent()?;
        let staging_dir = dir.parent()?.to_str()?.to_string();
        let moved = AppConfig { staging_dir, ..config.clone() };
        // Stricter than `staged`, as nothing but the history says that this directory is ours
        let own = is_work_dir(dir.file_name()?.to_str()?) && self.fits(&moved);
        if !own || File::options().append(true).open(&self.part).is_err() {
            return None;
        }
        *config = moved;
        Some(self)
    }

    /// Remove the partial file, and its staging directory
    pub fn discard(&self, config: &AppConfig) {
        let _ = match (self.staged(config), self.part.parent()) {
            (Some(true), Some(dir)) => std::fs::remove_dir_all(dir),
            (Some(false), _) => {
                // The file first: with holes, it must not be there without the sidecar
                let removed = std::fs::remove_file(&self.part);
                Sidecar::remove(&self.part);
                removed
            }
            _ => Ok(()),
        };
    }
}

/// How to look a download up on ComicVine
#[derive(Debug, Clone)]
pub struct Lookup {
    pub vine: ComicVine,
    /// The publisher the comic's page is filed under
    pub hint: Option<&'static str>,
}

/// Longest a download waits to learn its series folder
const FOLDER_TIMEOUT: Duration = Duration::from_secs(5);

impl Lookup {
    pub fn new(vine: ComicVine, url: &str) -> Self {
        Self { vine, hint: comicvine::publisher_hint(url) }
    }

    /// The best match, unless it is doubtful
    async fn find(&self, parsed: &ParsedTitle) -> Result<Option<ComicVineMatch>> {
        let best = self.vine.search(parsed, self.hint).await?.into_iter().next();
        Ok(best.filter(|m| m.confidence() != Confidence::Low))
    }

    /// The `ComicInfo.xml` of a comic, adding what was found to `known`
    async fn xml(&self, title: &str, known: &mut Metadata) -> Result<String> {
        let parsed = comicvine::parse_title(title);
        let found = self.find(&parsed).await?.context("no confident ComicVine match")?;
        let meta = self.vine.metadata(&parsed, &found).await?;
        known.matched(&found);
        known.issue_id = meta.issue_id;
        Ok(comicinfo::xml(&meta))
    }

    /// `Volume name (start year)`, the same for every issue of a series, and the
    /// match it was named after. None for a weekly pack, or without a good match.
    async fn series(&self, title: &str) -> Result<Option<(String, ComicVineMatch)>> {
        if naming::is_weekly_pack(title) {
            return Ok(None);
        }
        let parsed = comicvine::parse_title(title);
        // One at a time, so that waiting for the others does not use up the timeout
        let _turn = self.vine.turn.lock().await;
        let deadline = tokio::time::Instant::now() + FOLDER_TIMEOUT;
        let found = tokio::time::timeout_at(deadline, self.find(&parsed)).await.context("ComicVine did not answer in time")??;
        let Some(found) = found else { return Ok(None) };
        let mut year = found.start_year;
        if year.is_none() {
            let meta = tokio::time::timeout_at(deadline, self.vine.metadata(&parsed, &found)).await;
            let date = meta.ok().and_then(Result::ok).and_then(|m| m.date);
            year = date.and_then(|d| d.get(..4)?.parse().ok()).or(parsed.year);
        }
        let folder = naming::series_folder(&found.name, year);
        Ok(folder.map(|folder| (folder, ComicVineMatch { start_year: year, ..found })))
    }
}

/// The speed of a transfer: a moving average, in which each moment counts less the longer ago it is
#[derive(Debug, Clone)]
pub struct Rate {
    start: Instant,
    last: Instant,
    /// When data last came in
    moved: Instant,
    /// How much of the file is there
    bytes: u64,
    /// In bytes per second, with zero for all the time before `start`
    average: f64,
}

impl Rate {
    /// A transfer that goes on from `bytes`, which do not count
    fn new(now: Instant, bytes: u64) -> Self {
        Self { start: now, last: now, moved: now, bytes, average: 0.0 }
    }

    fn is_stalled(&self) -> bool {
        self.last - self.moved >= STALLED
    }

    /// `bytes` of the file are there `now`
    fn add(&mut self, now: Instant, bytes: u64) {
        let came = bytes.saturating_sub(self.bytes);
        if came > 0 && self.is_stalled() {
            // The pause says nothing about the speed from here on
            *self = Self::new(now, bytes);
            return;
        }
        let seconds = now.saturating_duration_since(self.last).as_secs_f64();
        if seconds == 0.0 {
            // Counted with the next ones
            return;
        }
        let old = (-seconds / RATE_WINDOW).exp();
        self.average = self.average * old + came as f64 / seconds * (1.0 - old);
        (self.last, self.bytes) = (now, bytes);
        if came > 0 {
            self.moved = now;
        }
    }

    /// In bytes per second, or None while there is none to tell
    fn speed(&self) -> Option<f64> {
        let elapsed = self.last - self.start;
        if elapsed < RATE_WARM_UP || self.is_stalled() {
            return None;
        }
        // Without the time before the start
        Some(self.average / (1.0 - (-elapsed.as_secs_f64() / RATE_WINDOW).exp()))
    }
}

#[derive(Debug, Clone)]
pub struct DownloadTask {
    pub id: u64,
    pub title: String,
    /// The comic's page
    pub url: String,
    /// What there is to choose from while `Choosing`
    pub groups: Vec<DownloadGroup>,
    /// The mirrors of the book, and what became of each
    pub mirrors: Vec<(DownloadMirror, MirrorState)>,
    /// The text file with links to open in a browser
    pub links_file: Option<PathBuf>,
    /// Where the finished download ended up
    pub saved: Option<Saved>,
    pub status: DownloadStatus,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    /// Set while a file is being written
    rate: Option<Rate>,
    pub error: Option<String>,
    pub sync: SyncState,
    pub options: DownloadOptions,
    pub meta: Metadata,
    /// The address of its cover
    pub cover: Option<String>,
    /// What is done to it now that all of it is there
    pub step: Option<Step>,
    /// What happened to it in this session, and when
    pub log: Vec<(Instant, String)>,
}

impl DownloadTask {
    pub fn new(id: u64, title: String, page_url: String) -> Self {
        Self {
            id,
            title,
            url: page_url,
            groups: Vec::new(),
            mirrors: Vec::new(),
            links_file: None,
            saved: None,
            status: DownloadStatus::Pending,
            bytes_downloaded: 0,
            total_bytes: 0,
            rate: None,
            error: None,
            sync: SyncState::None,
            options: DownloadOptions::default(),
            meta: Metadata::default(),
            cover: None,
            step: None,
            log: Vec::new(),
        }
    }

    /// A new download, with what the title says about it
    pub fn queued(id: u64, title: String, page_url: String, options: DownloadOptions) -> Self {
        let mut task = Self { options, ..Self::new(id, title, page_url) };
        task.meta = Metadata::from_title(&task.title);
        task
    }

    pub fn with_cover(self, cover: Option<String>) -> Self {
        Self { cover, ..self }
    }

    /// Take in what the running download reports. Returns whether it went well, once
    /// it ended by itself.
    pub fn apply(&mut self, event: DownloadEvent) -> Option<bool> {
        self.apply_at(event, Instant::now())
    }

    fn apply_at(&mut self, event: DownloadEvent, now: Instant) -> Option<bool> {
        let mut ended = None;
        if let Some(line) = self.log_line(&event) {
            // Not for ever, if it is tried again and again
            if self.log.len() >= MAX_LOG {
                self.log.remove(0);
            }
            self.log.push((now, line));
        }
        match (&event, &mut self.rate) {
            (DownloadEvent::Progress { downloaded, .. }, Some(rate)) => rate.add(now, *downloaded),
            (DownloadEvent::Started { offset, .. }, rate) => *rate = Some(Rate::new(now, *offset)),
            // Another mirror, or the end of the transfer
            (_, rate) => *rate = None,
        }
        match event {
            DownloadEvent::Mirrors(mirrors) => {
                self.mirrors = mirrors
                    .into_iter()
                    .map(|mirror| {
                        let state = match mirror.source_type {
                            SourceType::Direct => MirrorState::Untried,
                            SourceType::External => MirrorState::External,
                        };
                        (mirror, state)
                    })
                    .collect();
            }
            DownloadEvent::Mirror { index, state } => {
                if state == MirrorState::Trying {
                    // The zip of the mirror before could not be unpacked
                    if self.status == DownloadStatus::Extracting {
                        self.status = DownloadStatus::Downloading;
                    }
                    self.bytes_downloaded = 0;
                    self.total_bytes = 0;
                    self.step = None;
                }
                if let MirrorState::Failed(reason) = &state {
                    let next = self.mirrors.iter().skip(index + 1).find(|(_, s)| *s == MirrorState::Untried);
                    if let (Some((failed, _)), Some((next, _))) = (self.mirrors.get(index), next) {
                        self.error = Some(format!("{} failed ({reason}), trying {}...", failed.label, next.label));
                    }
                }
                if let Some(mirror) = self.mirrors.get_mut(index) {
                    mirror.1 = state;
                }
            }
            DownloadEvent::Progress { downloaded, total } => {
                self.bytes_downloaded = downloaded;
                self.total_bytes = total;
            }
            DownloadEvent::Started { resume, offset } => {
                self.bytes_downloaded = offset;
                self.total_bytes = resume.total;
                self.options.resume = Some(resume);
            }
            DownloadEvent::Matched(found) => {
                self.meta = Metadata { issue_id: found.issue_id.or(self.meta.issue_id), ..found };
            }
            DownloadEvent::Step(step) => self.step = Some(step),
            DownloadEvent::Extracting { size } => {
                // It may have been cancelled while this was on its way
                if self.status == DownloadStatus::Downloading {
                    self.status = DownloadStatus::Extracting;
                }
                self.bytes_downloaded = size;
                self.total_bytes = size;
            }
            // Also when cancelled too late: the file is there, so say so
            DownloadEvent::Finished(Ok(Outcome::Saved(saved))) => {
                ended = Some(true);
                self.status = DownloadStatus::Completed;
                self.bytes_downloaded = saved.size;
                self.total_bytes = saved.size;
                self.error = saved.note.clone();
                self.saved = Some(saved);
                self.options.resume = None;
            }
            DownloadEvent::Finished(Ok(Outcome::LinksSaved(path))) => {
                // Nothing was downloaded
                ended = Some(false);
                self.status = DownloadStatus::LinksSaved;
                self.bytes_downloaded = 0;
                self.total_bytes = 0;
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.error = Some(format!("open the links in {name}"));
                self.links_file = Some(path);
                self.forget_missing_partial();
            }
            DownloadEvent::Finished(Ok(Outcome::Choose(groups))) => {
                // A partial file is of a book nobody chose
                self.discard_partial();
                if self.status != DownloadStatus::Cancelled {
                    self.status = DownloadStatus::Choosing;
                    self.error = Some(format!("{} books on this page", groups.len()));
                    self.groups = groups;
                }
            }
            DownloadEvent::Finished(Ok(Outcome::Cancelled)) if self.status == DownloadStatus::Paused => {
                self.error = None;
                self.forget_missing_partial();
                // The last progress may be of a mirror that was only just tried
                let partial = self.options.resume.as_ref().and_then(|r| Some((r.there()?, r.total)));
                (self.bytes_downloaded, self.total_bytes) = partial.unwrap_or_default();
            }
            DownloadEvent::Finished(Ok(Outcome::Cancelled)) => {
                self.status = DownloadStatus::Cancelled;
                self.error = None;
                self.discard_partial();
            }
            DownloadEvent::Finished(Err(e)) => {
                self.forget_missing_partial();
                if self.status == DownloadStatus::Cancelled {
                    self.discard_partial();
                } else {
                    ended = Some(false);
                    self.status = DownloadStatus::Failed;
                    self.error = Some(format!("{:#}", e));
                }
            }
        }
        ended
    }

    /// What the log says of an event, unless it is only progress
    fn log_line(&self, event: &DownloadEvent) -> Option<String> {
        let label = |index: usize| self.mirrors.get(index).map_or("a mirror", |(m, _)| m.label.as_str());
        Some(match event {
            DownloadEvent::Progress { .. }
            | DownloadEvent::Mirror { state: MirrorState::Untried | MirrorState::External, .. } => {
                return None;
            }
            DownloadEvent::Mirrors(mirrors) => format!("Mirrors found: {}", mirrors.len()),
            DownloadEvent::Mirror { index, state: MirrorState::Trying } => format!("Trying {}", label(*index)),
            DownloadEvent::Mirror { index, state: MirrorState::Succeeded } => format!("{} worked", label(*index)),
            DownloadEvent::Mirror { index, state: MirrorState::Failed(why) } => format!("{} failed: {why}", label(*index)),
            DownloadEvent::Started { resume, offset } if *offset == resume.total && *offset > 0 => {
                format!("All {} are there", size(*offset))
            }
            DownloadEvent::Started { offset: 0, .. } => "Transfer started".into(),
            DownloadEvent::Started { offset, .. } => format!("Transfer goes on from {}", size(*offset)),
            DownloadEvent::Matched(found) => format!("ComicVine: {}", found.series.as_deref().unwrap_or("found")),
            DownloadEvent::Extracting { size: bytes } => format!("Downloaded {}", size(*bytes)),
            DownloadEvent::Step(step) => step.label().into(),
            DownloadEvent::Finished(Ok(Outcome::Saved(saved))) => format!("Saved to {}", config::short(&saved.folder)),
            DownloadEvent::Finished(Ok(Outcome::LinksSaved(_))) => "Saved links for a browser".into(),
            DownloadEvent::Finished(Ok(Outcome::Choose(groups))) => format!("Books to choose from: {}", groups.len()),
            DownloadEvent::Finished(Ok(Outcome::Cancelled)) if self.status == DownloadStatus::Paused => "Paused".into(),
            DownloadEvent::Finished(Ok(Outcome::Cancelled)) => "Cancelled".into(),
            DownloadEvent::Finished(Err(e)) => format!("Failed: {e:#}"),
        })
    }

    /// Once the partial file is gone, its directory is not ours to remove either: it may
    /// hold a finished comic that could not be moved out
    pub fn forget_missing_partial(&mut self) {
        self.options.resume.take_if(|r| !r.part.is_file());
    }

    /// Remove the partial file of a download that will not go on
    pub fn discard_partial(&mut self) {
        if let Some(resume) = self.options.resume.take() {
            resume.discard(&self.options.config);
        }
    }

    pub fn progress_percent(&self) -> f64 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        (self.bytes_downloaded as f64 / self.total_bytes as f64) * 100.0
    }

    /// In bytes per second, once it is known
    pub fn speed(&self) -> Option<f64> {
        self.rate.as_ref()?.speed()
    }

    /// How long the rest will take, if that can be told
    pub fn time_left(&self) -> Option<Duration> {
        // Nothing is left of a file of unknown size
        let left = self.total_bytes.saturating_sub(self.bytes_downloaded);
        let seconds = left as f64 / self.speed()?;
        (left > 0 && seconds <= MAX_ETA).then(|| Duration::from_secs_f64(seconds))
    }

    /// The mirror being tried and its place among the direct ones, as "Mirror 2/3"
    pub fn active_mirror(&self) -> Option<String> {
        let direct = self.mirrors.iter().filter(|(m, _)| m.source_type == SourceType::Direct);
        let total = direct.clone().count();
        direct
            .enumerate()
            .find(|(_, (_, state))| *state == MirrorState::Trying)
            .map(|(i, (m, _))| format!("{} {}/{total}", m.label, i + 1))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MirrorState {
    Untried,
    Trying,
    Succeeded,
    /// Why, in a few words
    Failed(String),
    /// Needs a browser
    External,
}

/// What a running download reports back to the app
pub enum DownloadEvent {
    /// The mirrors of the book on the comic's page
    Mirrors(Vec<DownloadMirror>),
    /// What happened to the mirror at this index
    Mirror {
        index: usize,
        state: MirrorState,
    },
    Progress {
        downloaded: u64,
        total: u64,
    },
    /// A file is being written: where to, from where, and how much of it is there
    Started {
        resume: Resume,
        offset: u64,
    },
    /// What ComicVine knows of the comic
    Matched(Metadata),
    /// A download of this many bytes is about to be unpacked or checked
    Extracting {
        size: u64,
    },
    /// What is now done to it
    Step(Step),
    Finished(Result<Outcome>),
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Saved(Saved),
    /// Only links for a browser could be saved, to this file
    LinksSaved(PathBuf),
    /// Nothing was downloaded: the page has these books, and none was asked for
    Choose(Vec<DownloadGroup>),
    Cancelled,
}

/// A download in its own folder
#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    /// Bytes downloaded
    pub size: u64,
    pub folder: PathBuf,
    /// How many files a zip pack was unpacked into
    pub files: Option<usize>,
    /// Why a comic has another name, or a `.cbr` was not converted
    pub note: Option<String>,
    /// The files of this download, for syncing
    pub paths: Vec<PathBuf>,
}

/// How one attempt on a mirror ended
enum Attempt {
    Saved(Saved),
    Cancelled,
    Failed(Failure),
}

/// A mirror that did not work; the next one may
struct Failure {
    reason: String,
    /// A page that may still work in a browser
    browser_url: Option<Url>,
    /// The connection failed, so the same mirror may work later
    offline: bool,
}

/// HTTP client shared by searches and downloads
pub fn http_client() -> Result<Client> {
    Ok(client_builder().build()?)
}

pub(crate) fn client_builder() -> reqwest::ClientBuilder {
    // No total timeout: large files may take long as long as data keeps flowing.
    Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        // Keeps our own Referer across redirects
        .referer(false)
}

/// Download a comic from its page into the output directory, trying each mirror of
/// it in turn, and never those of another book there.
/// Stops and removes the partial file when `cancel` is sent to or dropped.
pub async fn download_comic(
    client: &Client,
    page_url: &str,
    title: &str,
    options: &DownloadOptions,
    mut cancel: oneshot::Receiver<()>,
    report: &(impl Fn(DownloadEvent) + Sync),
) -> Result<Outcome> {
    // Fail before downloading what could not be stored
    let dir = options.config.output_path();
    tokio::fs::create_dir_all(&dir).await.context("Failed to create download directory")?;
    let groups = tokio::select! {
        biased;
        _ = &mut cancel => return Ok(Outcome::Cancelled),
        groups = scraper::get_download_groups(client, page_url) => groups?,
    };
    let found = match &options.book {
        None if groups.len() > 1 => return Ok(Outcome::Choose(groups)),
        None => groups.into_iter().next(),
        Some(book) => groups.into_iter().find(|g| g.title == *book),
    };
    let mirrors = found.context("The page no longer lists this book")?.mirrors;
    report(DownloadEvent::Mirrors(mirrors.clone()));
    let mut options = options.clone();
    let mut warning = None;
    if let Some(series) = &options.series {
        let found = tokio::select! {
            biased;
            _ = &mut cancel => return Ok(Outcome::Cancelled),
            found = series.series(title) => found,
        };
        // It costs the folder, never the download
        let found = found.unwrap_or_else(|e| {
            warning = Some(format!("no series folder: {e:#}"));
            None
        });
        options.folder = found.map(|(folder, found)| {
            let mut known = Metadata::from_title(title);
            known.matched(&found);
            report(DownloadEvent::Matched(known));
            folder
        });
    }
    let mut outcome = download_from_mirrors(client, &mirrors, title, &options, cancel, report).await?;
    if let Outcome::Saved(saved) = &mut outcome {
        saved.note = saved.note.take().or(warning);
    }
    Ok(outcome)
}

/// Try the mirrors, and leave no partial file unless the app quits, the user pauses or, for a
/// resumable download, the network failed
async fn download_from_mirrors(
    client: &Client,
    mirrors: &[DownloadMirror],
    title: &str,
    options: &DownloadOptions,
    cancel: oneshot::Receiver<()>,
    report: &(impl Fn(DownloadEvent) + Sync),
) -> Result<Outcome> {
    let mut resume = options.resume.clone().filter(|r| r.fits(&options.config));
    let result = try_mirrors(client, mirrors, title, options, &mut resume, cancel, report).await;
    let keep = options.keep_partial.load(Ordering::Relaxed);
    if let (Ok(Outcome::Cancelled), Some(resume), false) = (&result, resume, keep) {
        resume.discard(&options.config);
    }
    result
}

/// Try the direct mirrors in order, then save the links that need a browser.
/// `resume` is the partial file that the next one may go on from. After the last one it
/// is only there still if a later try may.
async fn try_mirrors(
    client: &Client,
    mirrors: &[DownloadMirror],
    title: &str,
    options: &DownloadOptions,
    resume: &mut Option<Resume>,
    mut cancel: oneshot::Receiver<()>,
    report: &(impl Fn(DownloadEvent) + Sync),
) -> Result<Outcome> {
    let mut failures = Vec::new();
    let mut links: Vec<(&str, String)> =
        mirrors.iter().filter(|m| m.source_type == SourceType::External).map(|m| (m.label.as_str(), m.url.clone())).collect();

    let mut direct: Vec<_> = mirrors.iter().enumerate().filter(|(_, m)| m.source_type == SourceType::Direct).collect();
    // Whether every one of them could not be reached, or broke off, and whether that is so
    // of the one the partial file came from
    let mut offline = !direct.is_empty();
    let mut source_offline = None;
    // The mirror the partial file came from goes first
    if let Some(resume) = &*resume {
        direct.sort_by_key(|(_, m)| m.url != resume.url);
    }
    for (index, mirror) in direct {
        if is_cancelled(&mut cancel) {
            return Ok(Outcome::Cancelled);
        }
        let update = |state| report(DownloadEvent::Mirror { index, state });
        update(MirrorState::Trying);
        match try_mirror(client, &mirror.url, title, options, resume, &mut cancel, report).await? {
            Attempt::Saved(saved) => {
                update(MirrorState::Succeeded);
                return Ok(Outcome::Saved(saved));
            }
            Attempt::Cancelled => return Ok(Outcome::Cancelled),
            Attempt::Failed(Failure { reason, browser_url, offline: unreachable }) => {
                offline &= unreachable;
                if resume.as_ref().is_some_and(|r| r.url == mirror.url) {
                    source_offline = Some(unreachable);
                }
                failures.push(format!("{}: {reason}", mirror.label));
                update(MirrorState::Failed(reason));
                if let Some(url) = browser_url.map(String::from)
                    && links.iter().all(|(_, known)| *known != url)
                {
                    links.push((&mirror.label, url));
                }
            }
        }
    }
    if is_cancelled(&mut cancel) {
        return Ok(Outcome::Cancelled);
    }
    // Another one that is gone says nothing about it
    let later = options.resumable && source_offline.unwrap_or(offline);
    if let Some(partial) = resume.take_if(|_| !later) {
        partial.discard(&options.config);
    }

    if links.is_empty() {
        let count = match failures.len() {
            1 => "1 mirror".to_string(),
            n => format!("All {n} mirrors"),
        };
        anyhow::bail!("{count} failed ({})", failures.join("; "));
    }
    let dir = options.config.output_path().join(options.folder.as_deref().unwrap_or(""));
    save_links(&dir, title, &links, &failures).await.map(Outcome::LinksSaved)
}

fn is_cancelled(cancel: &mut oneshot::Receiver<()>) -> bool {
    !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty))
}

/// Write the links to open in a browser to `<title>_links.txt`
async fn save_links(dir: &Path, title: &str, links: &[(&str, String)], failures: &[String]) -> Result<PathBuf> {
    let mut content = format!("Title: {title}\n\nOpen one of these links in a browser to download the comic:\n\n");
    for (label, url) in links {
        content += &format!("{label}: {url}\n");
    }
    if !failures.is_empty() {
        content += "\nDirect mirrors that failed:\n";
        for failure in failures {
            content += &format!("- {failure}\n");
        }
    }
    tokio::fs::create_dir_all(dir).await.context("Failed to create download directory")?;
    let path = dir.join(format!("{}_links.txt", safe_filename(title)));
    tokio::fs::write(&path, content).await.context("Failed to save links")?;
    Ok(path)
}

/// A directory of one attempt's own to work in, removed with what is left in it
struct Staging {
    path: PathBuf,
    keep: bool,
    /// The partial file, usually in here. Free while the finished download is worked
    /// on, until the original is moved back to it.
    part: PathBuf,
    /// [`DownloadOptions::keep_partial`]
    keep_partial: Arc<AtomicBool>,
    /// Tells [`sweep`] that this is in use. None if the file system cannot lock, where
    /// `sweep` cannot either.
    lock: Option<File>,
}

/// What [`hold`] opens on Windows
const LOCK: &str = ".lock";

/// Lock a staging directory, for as long as the result is open
#[cfg(unix)]
pub(crate) fn hold(dir: &Path) -> std::io::Result<File> {
    let file = File::open(dir)?;
    file.try_lock()?;
    Ok(file)
}

/// Windows locks no directory, so this opens a file in it that nobody else may open to write then.
/// As it may still be deleted, whoever holds the directory can remove it.
#[cfg(windows)]
pub(crate) fn hold(dir: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_DELETE: u32 = 4;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let mut options = File::options();
    options.create(true).truncate(false).write(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    options.open(dir.join(LOCK)).map_err(|e| match e.raw_os_error() {
        Some(ERROR_SHARING_VIOLATION) => std::io::ErrorKind::WouldBlock.into(),
        _ => e,
    })
}

/// Whether [`Staging::create`] gives such names. The user may have a "baxter-comics".
fn is_work_dir(name: &str) -> bool {
    let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix("baxter-").and_then(|n| n.split_once('-')).is_some_and(|(pid, n)| number(pid) && number(n))
}

/// Whether a staging directory is one that this process made, if not an earlier one of its number
pub fn is_of_this_process(dir: &Path) -> bool {
    let own = format!("baxter-{}-", std::process::id());
    dir.file_name().is_some_and(|name| name.to_string_lossy().starts_with(&own))
}

/// Whether an error names a staging directory, which then may hold a comic
pub fn names_work_dir(error: &str) -> bool {
    error.split(['/', '\\']).any(is_work_dir)
}

/// Whether an error names a directory that [`Staging::keep_comic`] made
pub fn names_kept_dir(error: &str) -> bool {
    error.split(['/', '\\']).any(|n| n.strip_prefix("kept-").is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit())))
}

/// Give the staging directory that an error says holds a comic a name that nothing removes,
/// before the error is forgotten
pub fn keep_named(error: &str) -> std::io::Result<()> {
    let own = |path: &&Path| path.file_name().and_then(|n| n.to_str()).is_some_and(is_work_dir);
    let dir = error.strip_prefix("Kept ").and_then(|rest| Path::new(rest).ancestors().find(own));
    let Some(dir) = dir.filter(|dir| dir.is_absolute()) else { return Ok(()) };
    match std::fs::rename(dir, kept_name(dir)) {
        // The user took it away, unless its drive is away
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir.parent().is_some_and(Path::is_dir) => Ok(()),
        renamed => renamed,
    }
}

/// A free name for a staging directory whose comic is left to the user
fn kept_name(dir: &Path) -> PathBuf {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let name = name.strip_prefix("baxter-").unwrap_or(&name);
    let mut to = dir.with_file_name(format!("kept-{name}"));
    for n in 2.. {
        if to.symlink_metadata().is_err() {
            break;
        }
        to = dir.with_file_name(format!("kept-{name}-{n}"));
    }
    to
}

/// Remove the staging directories that a killed baxter left. `entries` must be all there
/// are, with the history locked. At startup only.
pub fn sweep(config: &AppConfig, entries: &[Entry]) {
    entries.iter().filter(|e| e.state != State::Cancelled).for_each(restore);
    // Downloads may start meanwhile, and theirs is unlocked for a moment while a comic is kept
    let dirs = leftovers(config, entries).into_iter().filter(|dir| !is_of_this_process(dir));
    let held: Vec<_> = dirs.filter_map(|dir| hold(&dir).ok().map(|lock| (dir, lock))).collect();
    for (dir, _lock) in held {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The staging directories that nobody needs, unless a process works in one: only those that
/// [`hold`] can lock may be removed. Those are not among them that hold a partial file one of
/// `entries` goes on with, that a paused one names, or that an earlier version said it kept a
/// comic in; now such a one is renamed to `kept-`. `entries` must be all there are.
pub fn leftovers(config: &AppConfig, entries: &[Entry]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in [config.staging_root(), config.output_path()] {
        for dir in std::fs::read_dir(root).into_iter().flatten().flatten() {
            let name = dir.file_name();
            let Some(text) = name.to_str().filter(|n| is_work_dir(n)) else { continue };
            let used = entries.iter().any(|e| {
                let wanted = if e.paused { e.partial() } else { e.resume() };
                wanted.is_some_and(|r| r.part.parent().and_then(Path::file_name) == Some(&name))
                    || e.error.as_ref().is_some_and(|why| why.contains(text))
            });
            if used || !dir.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            found.push(dir.path());
        }
    }
    found
}

/// Bring the staging directory of a download back to only its partial file, if baxter ended
/// while it worked on the whole one. That may have another name by then.
fn restore(entry: &Entry) {
    let Some((part, dir)) = entry.part.as_deref().and_then(|part| Some((part, part.parent()?))) else { return };
    let own = dir.file_name().and_then(|name| name.to_str()).is_some_and(is_work_dir);
    if !own || part.extension().is_none_or(|e| e != "part") {
        return;
    }
    let Ok(_held) = hold(dir) else { return };
    if !part.is_file() && entry.total_bytes > 0 {
        let files = archive::files_under(dir).unwrap_or_default();
        let whole = files.iter().find(|f| f.metadata().is_ok_and(|m| m.len() == entry.total_bytes));
        if let Some(whole) = whole {
            let _ = config::replace(whole, part);
        }
    }
    if part.is_file() {
        clear_beside(dir, part);
    }
}

/// Remove all in a staging directory but the partial file and what tells of its holes: the next
/// run would take its own half-done files there for other comics
fn clear_beside(dir: &Path, part: &Path) {
    let sidecar = Sidecar::path(part);
    let kept = |e: &std::fs::DirEntry| e.path() == part || e.path() == sidecar || e.file_name() == LOCK;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| !kept(e)) {
        let _ = match entry.file_type() {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(entry.path()),
            _ => std::fs::remove_file(entry.path()),
        };
    }
}

impl Staging {
    /// Make a new directory for one under `root`
    fn create(root: &Path) -> std::io::Result<(PathBuf, Option<File>)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(root)?;
        #[cfg_attr(windows, allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        // The temp directory is shared with other users
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("baxter-{}-{n}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => {
                    let lock = hold(&path);
                    // `sweep` of another process may have been faster
                    let busy = lock.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock);
                    if !busy && path.exists() {
                        return Ok((path, lock.ok()));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// The download was cancelled. If the app is quitting or it was paused, its bytes stay at `part`,
    /// moved there from `file` unless they are there already. Only renames, as not
    /// every file system has hard links.
    fn cancelled(&mut self, file: &Path) {
        if !self.keep_partial.load(Ordering::Relaxed) {
            let _ = std::fs::remove_file(&self.part);
            Sidecar::remove(&self.part);
        } else if self.part.is_file() || config::replace(file, &self.part).is_ok() {
            self.keep_part();
        }
        if self.keep {
            clear_beside(&self.path, &self.part);
        }
    }

    /// Leave the finished comic at `path`, in here, to the user. The directory gets a name
    /// that nothing removes. Returns where the comic is then.
    fn keep_comic(&mut self, path: &Path) -> PathBuf {
        self.keep = true;
        let Ok(inner) = path.strip_prefix(&self.path) else { return path.to_path_buf() };
        let to = kept_name(&self.path);
        let renamed = std::fs::rename(&self.path, &to).or_else(|_| {
            // Some file systems do not move what is open
            self.lock = None;
            std::fs::rename(&self.path, &to)
        });
        // If not, the history names the directory, and `sweep` heeds that
        if renamed.is_err() {
            return path.to_path_buf();
        }
        let kept = to.join(inner);
        self.path = to;
        kept
    }

    /// Outlive this attempt, unless a loose partial file is not in here
    fn keep_part(&mut self) {
        self.keep = self.part.starts_with(&self.path);
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.keep {
            // Closed first, as SMB and the like may not remove what is open
            self.lock = None;
            let _ = std::fs::remove_dir_all(&self.path);
        } else if let Some(lock) = self.lock.take() {
            // This process may go on with it, so it stays locked until that ends
            std::mem::forget(lock);
        }
    }
}

/// Download one mirror. An error is a local one, which no other mirror would fix.
async fn try_mirror(
    client: &Client,
    url: &str,
    title: &str,
    options: &DownloadOptions,
    resume: &mut Option<Resume>,
    cancel: &mut oneshot::Receiver<()>,
    report: &(impl Fn(DownloadEvent) + Sync),
) -> Result<Attempt> {
    // What is there if it has holes. One that is whole needs no sidecar any more.
    let mut noted = resume.as_ref().and_then(|r| Sidecar::load(&r.part));
    if let (Some(Ok(sidecar)), Some(r)) = (&noted, &*resume)
        && sidecar.first_hole().is_none()
    {
        Sidecar::remove(&r.part);
        noted = None;
    }
    // Where to go on, and the size the whole must still have
    let partial = match &noted {
        None => resume.as_ref().and_then(|r| {
            let len = std::fs::metadata(&r.part).ok()?.len();
            // Without a size to compare, only the same link is sure to be the same file
            let known = len > 0 && (r.total > 0 || r.url == url);
            known.then_some(Partial { at: len, total: r.total, validators: None })
        }),
        Some(Ok(sidecar)) if sidecar.there() > 0 => sidecar.first_hole().map(|at| {
            // Another server has its own
            let validators = if sidecar.url == url { sidecar.validators.clone() } else { Validators::default() };
            Partial { at, total: sidecar.total, validators: Some(validators) }
        }),
        // Nobody knows what is there
        Some(_) => None,
    };
    let opened = tokio::select! {
        biased;
        _ = &mut *cancel => return Ok(Attempt::Cancelled),
        opened = open_download(client, url, partial) => opened,
    };
    let Opened { response, browser_url, link, goes_on, offset } = match opened {
        Ok(opened) => opened,
        // Nothing was written, so a partial file is still good for the next mirror
        Err(failure) => return Ok(Attempt::Failed(failure)),
    };

    // After redirects, the final URL usually carries the real filename
    let disposition = response.headers().get(CONTENT_DISPOSITION).and_then(|v| std::str::from_utf8(v.as_bytes()).ok());
    let config = &options.config;
    // A partial file stays where it is, even if it is started over
    let resumed = resume.take();
    let (dir, lock) = match resumed.as_ref().map(|r| (r.part.parent(), r.staged(config))) {
        Some((Some(dir), Some(true))) => (dir.to_path_buf(), hold(dir).ok()),
        // Its own even without local staging, so that downloads of one name stay
        // apart. A loose partial file of an earlier version is in the output directory.
        found => {
            let local = found.is_none() && config.use_local_staging;
            let root = if local { config.staging_root() } else { config.output_path() };
            Staging::create(&root).context("Failed to create staging directory")?
        }
    };
    let given = comic_filename(response.url(), disposition);
    let nameless = given.is_none();
    // Already whole: this answer may not name it, but its partial file was named after it
    let whole = response.status() == StatusCode::RANGE_NOT_SATISFIABLE;
    let known = resumed.as_ref().filter(|_| whole).and_then(|r| r.part.file_stem()?.to_str());
    let mut name = given.unwrap_or_else(|| format!("{}.cbz", known.map_or_else(|| safe_filename(title), String::from)));
    name = saved_name(config, name);
    let dest = dir.join(name);

    // Download to a temp file, so that a finished name means a finished file
    let temp_path = resumed.map_or_else(|| dest.with_extension("part"), |r| r.part);
    let mut staging =
        Staging { path: dir, keep: false, part: temp_path.clone(), keep_partial: options.keep_partial.clone(), lock };
    let holed = noted.as_ref().and_then(|noted| noted.as_ref().ok()).filter(|_| goes_on);
    let total = match holed {
        Some(sidecar) => sidecar.total,
        None if whole => offset,
        None => response.content_length().map_or(0, |length| offset + length),
    };
    let validators = Validators::of(response.headers());
    let sidecar = match holed {
        // By now from this mirror
        Some(sidecar) => Some(sidecar.from_now(url.into(), validators)),
        None if !goes_on && options.connections() > 1 && total >= options.tuning.min_size && may_have_parts(&response) => {
            Some(Sidecar::new(url.into(), total, validators))
        }
        None => None,
    };
    let from = Resume { part: temp_path.clone(), url: url.into(), total };
    let there = sidecar.as_ref().map_or(offset, Sidecar::there);
    report(DownloadEvent::Started { resume: from.clone(), offset: there });
    let body = match sidecar {
        Some(sidecar) => {
            let wanted = || options.connections();
            let (part, limit, tuning) = (temp_path.as_path(), &*options.limit, options.tuning);
            Transfer { link, part, limit, wanted: &wanted, tuning, sidecar }.run(response, offset, cancel, report).await
        }
        // Not if it goes on: then it has no holes, whatever a sidecar says that could not be removed
        None => match if goes_on { Ok(()) } else { Sidecar::start_over(&temp_path) }.context("Failed to create temp file") {
            Ok(()) => write_body(response, &temp_path, offset, &options.limit, cancel, report).await,
            Err(e) => Err(e),
        },
    };
    let written = match body {
        Ok(Some(size)) => tokio::fs::rename(&temp_path, &dest).await.map(|()| Some(size)).context("Failed to finalize download"),
        stopped => stopped,
    };
    match &written {
        // Only now is it known how long the whole is, which `restore` tells it by
        Ok(Some(size)) if total == 0 => report(DownloadEvent::Started { resume: Resume { total: *size, ..from }, offset: *size }),
        Ok(Some(_)) => {}
        Ok(None) => staging.cancelled(&temp_path),
        // The connection broke, but what came through is good: the next mirror may go on
        Err(e) if is_broken_off(e) => {
            staging.keep_part();
            *resume = Some(from);
        }
        // The disk is full, or its server away. Once that is over, a retry goes on from here.
        Err(e) if options.resumable && e.downcast_ref::<std::io::Error>().is_some() && temp_path.try_exists().unwrap_or(true) => {
            staging.keep_part();
        }
        Err(_) => {
            let _ = tokio::fs::remove_file(&temp_path).await;
            Sidecar::remove(&temp_path);
        }
    }
    match written {
        Ok(Some(size)) => {
            // Only a guess called it a comic
            let dest = if nameless && archive::is_pack(&dest) {
                let pack = dest.with_extension("zip");
                tokio::fs::rename(&dest, &pack).await.context("Failed to finalize download")?;
                pack
            } else {
                dest
            };
            // As it will be named, which its contents decide
            let named = container::proper_name(&dest);
            let is_cbr = has_extension(&named, &["cbr"]);
            let will_be_cbz = has_extension(&named, &["cbz"])
                || (config.auto_unzip && archive::is_zip(&dest))
                || (config.convert_cbr && is_cbr);
            // A failed lookup costs the tags, never the download
            let mut xml = None;
            let mut warning = None;
            let mut known = Metadata::from_title(title);
            if let Some(tag) = options.tag.as_ref().filter(|_| will_be_cbz) {
                tokio::select! {
                    biased;
                    // The download is dropped with its staging directory, unless the app quits
                    _ = &mut *cancel => {
                        staging.cancelled(&dest);
                        return Ok(Attempt::Cancelled);
                    }
                    found = tag.xml(title, &mut known) => match found {
                        Ok(found) => xml = Some(found),
                        Err(e) => warning = Some(format!("no ComicInfo.xml: {e:#}")),
                    },
                }
            }
            if known.volume_id.is_some() {
                report(DownloadEvent::Matched(known));
            }
            let checked = will_be_cbz && (config.verify_archives || config.optimize_images);
            if checked || (config.auto_unzip && archive::is_zip(&dest)) || (config.convert_cbr && is_cbr) {
                report(DownloadEvent::Extracting { size });
            }
            match place(dest, title, options, staging, xml, cancel, report).await? {
                Ok(archive::Placed { folder, extracted, note, files, .. }) => {
                    let paths = files.iter().map(|f| folder.join(f)).collect();
                    let note = note.or(warning);
                    Ok(Attempt::Saved(Saved { size, folder, files: extracted, note, paths }))
                }
                Err(archive::Failure::Cancelled) => Ok(Attempt::Cancelled),
                Err(archive::Failure::Invalid(reason)) => Ok(Attempt::Failed(Failure { reason, browser_url, offline: false })),
                Err(archive::Failure::Local(e)) => Err(e),
            }
        }
        Ok(None) => Ok(Attempt::Cancelled),
        // Disk trouble
        Err(e) if e.downcast_ref::<std::io::Error>().is_some() => Err(e),
        Err(e) => {
            let network = e.downcast_ref::<reqwest::Error>();
            let reason = network.map_or_else(|| e.to_string(), |e| network_reason(e).to_string());
            Ok(Attempt::Failed(Failure { reason, browser_url, offline: is_broken_off(&e) }))
        }
    }
}

/// Move a finished download into its folder, unpacking and converting it off the
/// async threads. The outer error is a crash there.
async fn place(
    file: PathBuf,
    title: &str,
    options: &DownloadOptions,
    staging: Staging,
    xml: Option<String>,
    cancel: &mut oneshot::Receiver<()>,
    report: &(impl Fn(DownloadEvent) + Sync),
) -> Result<Result<archive::Placed, archive::Failure>> {
    let config = &options.config;
    let rules = Rules {
        unzip: config.auto_unzip,
        convert_cbr: config.convert_cbr,
        extractor: options.extractor,
        clean: config.clean_filenames,
        verify: config.verify_archives,
        spare: None,
    };
    let stem = folder_name(&file);
    let folder = folder_for(config, options.folder.clone(), title, &stem);
    let config = config.clone();
    let cancelled = Arc::new(AtomicBool::new(is_cancelled(cancel)));
    let flag = cancelled.clone();
    let (steps, mut taken) = mpsc::unbounded_channel();
    let mut task = tokio::task::spawn_blocking(move || {
        let is_cancelled = || flag.load(Ordering::Relaxed);
        // Fails only if nobody waits for the download any more
        let step = |step| _ = steps.send(step);
        let labels = Labels { folder: &folder, stem: &stem, xml: xml.as_deref() };
        put_away(&file, &config, labels, rules, staging, is_cancelled, step)
    });
    let placed = loop {
        tokio::select! {
            biased;
            // Once cancelled, `cancel` must not be polled again
            _ = &mut *cancel, if !cancelled.load(Ordering::Relaxed) => cancelled.store(true, Ordering::Relaxed),
            Some(step) = taken.recv() => report(DownloadEvent::Step(step)),
            placed = &mut task => break placed,
        }
    };
    Ok(match placed.context("Unpacking crashed")? {
        // A zip cut short by the cancel is not the mirror's fault
        Err(archive::Failure::Invalid(_)) if cancelled.load(Ordering::Relaxed) => Err(archive::Failure::Cancelled),
        placed => placed,
    })
}

/// What a download is called, and tagged with
struct Labels<'a> {
    folder: &'a str,
    stem: &'a str,
    /// The `ComicInfo.xml` to put into it
    xml: Option<&'a str>,
}

/// Place `file` into the folder of that name in the output directory, or into
/// the output directory itself if `folder` is empty, by way of `staging`. A
/// download that cannot be placed is kept, and the error says where. The original
/// stays whole until all is done, the move out of staging too, for when the app quits meanwhile.
fn put_away(
    file: &Path,
    config: &AppConfig,
    Labels { folder, stem, xml }: Labels,
    rules: Rules,
    mut staging: Staging,
    cancelled: impl Fn() -> bool,
    step: impl Fn(Step),
) -> Result<archive::Placed, archive::Failure> {
    step(Step::Packing);
    let output = config.output_path();
    let target = if folder.is_empty() { output.clone() } else { output.join(folder) };
    // In staging always a folder of its own: the staging directory itself is private
    let inner = if folder.is_empty() { stem } else { folder };
    let part = staging.part.clone();
    // Where the download is, should it have to be kept
    let mut stuck = file.to_path_buf();
    // On disk before it can count as finished. The file is closed by the end of this.
    let stored = config::sync_path(file).map_err(archive::Failure::from);
    let mut placed = stored
        .and_then(|()| archive::place(file, &staging.path.join(inner), stem, Rules { spare: Some(&part), ..rules }, &cancelled));
    // Checked and tagged while still in staging, which is removed if a check fails
    placed = placed.and_then(|mut placed| {
        if placed.files.iter().any(|name| has_extension(name, &["cbz"])) {
            step(Step::Checking);
        }
        for name in &placed.files {
            if has_extension(name, &["cbz"]) && placed.damaged.iter().all(|(known, _)| known != name) {
                let book = placed.folder.join(name);
                // That of a pack or a converted `.cbr` is at `part` already
                let spare = Some(part.as_path()).filter(|part| placed.book.is_some() && !part.exists());
                match postprocess::process(&book, config, spare, &cancelled) {
                    Ok(note) => placed.note = placed.note.take().or(note),
                    // The rest of a pack may be good
                    Err(archive::Failure::Invalid(why)) if placed.book.is_none() => placed.damaged.push((name.clone(), why)),
                    Err(archive::Failure::Local(e)) if placed.book.is_none() => {
                        placed.note = placed.note.take().or_else(|| Some(format!("{e:#}")));
                    }
                    Err(failure) => {
                        if let archive::Failure::Local(_) = failure {
                            stuck = book;
                        } else if spare.is_some_and(|spare| !spare.exists()) {
                            let _ = config::replace(&book, &part);
                        }
                        return Err(failure);
                    }
                }
            }
        }
        report_damaged(placed)
    });
    match placed {
        Ok(_) => {}
        // Kept elsewhere, but not yet
        Err(archive::Failure::Local(_)) => {}
        Err(archive::Failure::Cancelled) => staging.cancelled(file),
        Err(archive::Failure::Invalid(_)) => {
            let _ = std::fs::remove_file(&part);
        }
    }
    if let (Ok(placed), Some(xml)) = (&mut placed, xml) {
        let book = placed.book.as_ref().map(|name| placed.folder.join(name));
        if let Some(book) = book.filter(|b| has_extension(b, &["cbz"])) {
            step(Step::Tagging);
            if let Err(e) = comicinfo::inject(&book, xml, Some(part.as_path()).filter(|part| !part.exists())) {
                placed.note = Some(format!("no ComicInfo.xml: {e:#}"));
            }
        }
    }
    let kept = |path: &Path| format!("Kept {}", path.display());
    let quit = staging.keep_partial.clone();
    let quitting = || quit.load(Ordering::Relaxed);
    match placed {
        Ok(placed) => {
            step(Step::Moving);
            // A comic that nothing was changed in is itself the original. It may be at `part`
            // already, if it could not be tagged and then not be moved back either.
            let book = placed.book.as_ref().map(|name| placed.folder.join(name));
            let original = book.filter(|book| match part.exists() {
                true => !book.exists(),
                false => config::replace(book, &part).is_ok(),
            });
            let merged = match &original {
                Some(book) => std::fs::create_dir_all(&target)
                    .and_then(|()| archive::move_unique(&part, &target.join(book.file_name().unwrap_or_default()), &quitting))
                    .map(|at| at.file_name().map(PathBuf::from).into_iter().collect()),
                None => archive::merge(&placed.folder, &target, &quitting),
            };
            match merged {
                Ok(files) => {
                    let _ = std::fs::remove_file(&part);
                    Ok(archive::Placed { folder: target, files, ..placed })
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted && quitting() => {
                    staging.cancelled(file);
                    Err(archive::Failure::Cancelled)
                }
                Err(e) => {
                    // Only the finished comic is kept
                    let _ = match &original {
                        Some(book) => config::replace(&part, book),
                        None => std::fs::remove_file(&part),
                    };
                    let e = anyhow::Error::new(e).context(kept(&staging.keep_comic(&placed.folder)));
                    Err(archive::Failure::Local(e))
                }
            }
        }
        Err(archive::Failure::Local(e)) => {
            // Out of staging, to where it can be found
            let out = output.join(stuck.file_name().unwrap_or_default());
            let moved = archive::move_unique(&stuck, &out, &quitting);
            let _ = std::fs::remove_file(&part);
            let at = moved.unwrap_or_else(|_| staging.keep_comic(&stuck));
            Err(archive::Failure::Local(e.context(kept(&at))))
        }
        Err(other) => Err(other),
    }
}

/// Say which comics of a pack are damaged, or fail if all are
fn report_damaged(mut placed: archive::Placed) -> Result<archive::Placed, archive::Failure> {
    let Some((_, why)) = placed.damaged.first() else { return Ok(placed) };
    let books = placed.files.iter().filter(|f| has_extension(f, &archive::BOOK_EXTENSIONS)).count();
    if placed.damaged.len() == books {
        return Err(archive::Failure::Invalid(why.clone()));
    }
    let names: Vec<_> = placed.damaged.iter().map(|(f, _)| f.file_name().unwrap_or_default().to_string_lossy()).collect();
    let warning = format!("{} {} damaged", names.join(", "), if names.len() == 1 { "is" } else { "are" });
    placed.note = Some(match placed.note.take() {
        Some(note) => format!("{warning}; {note}"),
        None => warning,
    });
    Ok(placed)
}

/// The name to save a file under that a server calls `name`
fn saved_name(config: &AppConfig, name: String) -> String {
    if config.clean_filenames { naming::clean_name(&name) } else { name }
}

/// The folder in the output directory: the `given` one, or that of the series, or else one of its own
fn folder_for(config: &AppConfig, given: Option<String>, title: &str, stem: &str) -> String {
    let series = || config.group_by_series.then(|| naming::series_name(title)).flatten();
    given.or_else(series).unwrap_or_else(|| stem.to_string())
}

/// Where the comic `title` would be saved. `name` is what the server calls its file: a whole `.cbr`
/// or a `.zip` of pages. `found` is what ComicVine would say of its series, if it is asked.
pub fn preview(config: &AppConfig, extractor: Option<Extractor>, found: Option<(&str, u32)>, title: &str, name: &str) -> PathBuf {
    let name = PathBuf::from(saved_name(config, name.into()));
    let found = found.filter(|_| config.organize_series_folders);
    let given = found.and_then(|(series, year)| naming::series_folder(series, Some(year)));
    let folder = folder_for(config, given, title, &folder_name(&name));
    let unpacked = config.auto_unzip && archive::is_zip(&name);
    let converted = config.convert_cbr && extractor.is_some() && has_extension(&name, &["cbr"]);
    let name = if unpacked || converted { name.with_extension("cbz") } else { name };
    config.output_path().join(folder).join(name)
}

/// The folder for a downloaded file: its name without the extension
fn folder_name(file: &Path) -> String {
    let stem = safe_filename(&file.file_stem().unwrap_or_default().to_string_lossy());
    if stem == "." || stem == ".." { "download".to_string() } else { stem }
}

/// Whether it is the connection or the server that ended a transfer, and what came in is good
fn is_broken_off(error: &anyhow::Error) -> bool {
    error.downcast_ref::<reqwest::Error>().is_some() || error.downcast_ref::<segmented::Refused>().is_some()
}

fn network_reason(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timed out"
    } else if error.is_connect() {
        "connection failed"
    } else {
        "network error"
    }
}

/// What is there of a file that is to be gone on with
struct Partial {
    /// Where to go on
    at: u64,
    /// The size of the whole, 0 if it is not known
    total: u64,
    /// Set if it has holes: what the file must still be told by
    validators: Option<Validators>,
}

/// The answer to a request for a file
struct Opened {
    response: Response,
    /// The page to open in a browser if the body turns out to be unusable
    browser_url: Option<Url>,
    /// What was requested, before redirects
    link: Url,
    /// Whether the body is the rest of a partial file, from `offset` on. If not, it is the whole.
    goes_on: bool,
    offset: u64,
}

/// Whether it makes sense to ask for parts of the file that this is all of
fn may_have_parts(response: &Response) -> bool {
    let is =
        |name, value: &str| response.headers().get(name).is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(value.as_bytes()));
    let encoded = response.headers().contains_key(CONTENT_ENCODING) && !is(CONTENT_ENCODING, "identity");
    response.status() == StatusCode::OK && !encoded && !is(ACCEPT_RANGES, "none")
}

/// Request the file, rejecting error responses and web pages. A Pixeldrain file
/// page is swapped for its API URL, whether it is the link or a redirect leads there.
/// A server that cannot go on with the `partial` file sends all of it.
/// If all of it is there already, the response is a 416 without any of the file.
async fn open_download(client: &Client, url: &str, mut partial: Option<Partial>) -> Result<Opened, Failure> {
    let mut url = Url::parse(url).map_err(|_| Failure { reason: "invalid link".into(), browser_url: None, offline: false })?;
    let requested_host = url.host_str().map(String::from);
    let mut viewer: Option<Url> = None;
    let response = loop {
        if let Some(api) = scraper::pixeldrain_api_url(&url) {
            viewer = Some(std::mem::replace(&mut url, api));
        }
        let mut request = client.get(url.clone()).header(REFERER, SITE_REFERER);
        if let Some(Partial { at, .. }) = partial {
            request = request.header(RANGE, format!("bytes={at}-"));
        }
        let sent = request.send().await;
        let response = sent.map_err(|e| Failure {
            reason: network_reason(&e).into(),
            browser_url: viewer.clone().or_else(|| e.url().filter(|u| scraper::needs_browser(u)).cloned()),
            offline: true,
        })?;
        if viewer.is_none() && scraper::pixeldrain_api_url(response.url()).is_some() {
            url = response.url().clone();
            continue;
        }
        if let Some(known) = &partial {
            let fits = match response.status() {
                StatusCode::PARTIAL_CONTENT => continues(&response, known),
                StatusCode::RANGE_NOT_SATISFIABLE => known.validators.is_none() && is_whole(&response, known.at, known.total),
                _ => true,
            };
            if !fits {
                partial = None;
                continue;
            }
        }
        break response;
    };

    let is_html =
        response.headers().get(CONTENT_TYPE).is_some_and(|v| v.as_bytes().to_ascii_lowercase().starts_with(b"text/html"));
    // A redirect to a web page on another host is likely a file host we do not know
    let landing_page =
        is_html && response.url().host_str() != requested_host.as_deref() && !scraper::is_file_server(response.url());
    let browser_url = viewer.or_else(|| Some(response.url().clone()).filter(|u| landing_page || scraper::needs_browser(u)));
    if let Some(Partial { at, .. }) = partial.as_ref().filter(|_| response.status() == StatusCode::RANGE_NOT_SATISFIABLE) {
        return Ok(Opened { response, browser_url, link: url, goes_on: true, offset: *at });
    }
    let reason = if !response.status().is_success() {
        format!("HTTP {}", response.status().as_u16())
    } else if is_html {
        "web page instead of a comic".to_string()
    } else {
        let rest = partial.filter(|_| response.status() == StatusCode::PARTIAL_CONTENT);
        let (goes_on, offset) = (rest.is_some(), rest.map_or(0, |known| known.at));
        return Ok(Opened { response, browser_url, link: url, goes_on, offset });
    };
    Err(Failure { reason, browser_url, offline: false })
}

/// Whether a 206 answer is the rest of the partial file that is `known`
fn continues(response: &Response, known: &Partial) -> bool {
    let Some((start, last, size)) = segmented::content_range(response) else { return false };
    let same = start == known.at && (known.total == 0 || size == Some(known.total)) && size.is_none_or(|size| last < size);
    same && match &known.validators {
        // What is missing behind it is asked for anew
        Some(validators) => validators.agree(&Validators::of(response.headers())),
        // Some servers send less than they were asked for, which would pass for the whole
        None => size.is_none_or(|size| last + 1 == size),
    }
}

/// Whether a 416 answer says that the `len` bytes there are the whole file, which
/// was to have `total`
fn is_whole(response: &Response, len: u64, total: u64) -> bool {
    let range = response.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok());
    let size = range.and_then(|r| r.strip_prefix("bytes */")?.parse().ok());
    size == Some(len) && (total == 0 || total == len)
}

/// Wait until what was written to `file` is on disk
async fn sync_written(file: &mut tokio::fs::File) -> Result<()> {
    file.flush().await?;
    let same = file.try_clone().await?.into_std().await;
    Ok(tokio::task::spawn_blocking(move || config::sync(&same)).await??)
}

/// Stream the response body to `path` from `offset`, returning its size, or None if cancelled.
/// After a disk error, only what is known to be on disk is left there.
async fn write_body(
    response: Response,
    path: &Path,
    offset: u64,
    limit: &SpeedLimit,
    cancel: &mut oneshot::Receiver<()>,
    report: &(impl Fn(DownloadEvent) + Sync),
) -> Result<Option<u64>> {
    let total = response.content_length().map_or(0, |length| offset + length);
    let mut head = Vec::new();
    let mut file = if offset == 0 {
        tokio::fs::File::create(path).await.context("Failed to create temp file")?
    } else {
        let start = tokio::fs::File::open(path).await.context("Failed to read temp file")?;
        start.take(SNIFF_LEN as u64).read_to_end(&mut head).await.context("Failed to read temp file")?;
        // Not to append, as Windows would then not let it be cut back
        let mut file = tokio::fs::OpenOptions::new().write(true).open(path).await.context("Failed to open temp file")?;
        file.seek(std::io::SeekFrom::Start(offset)).await.context("Failed to open temp file")?;
        file
    };
    let mut downloaded = offset;
    let mut last_report = Instant::now();
    let whole = response.status() == StatusCode::RANGE_NOT_SATISFIABLE;
    let mut stream = response.bytes_stream();
    let mut stored = offset;

    let written: Result<Option<()>> = async {
        loop {
            // The body of a 416 is no part of the file, which is all there
            if whole {
                break;
            }
            // Only the wait for data is cancellable, so no file write is cut short
            let chunk = tokio::select! {
                chunk = stream.next() => chunk,
                _ = &mut *cancel => {
                    sync_written(&mut file).await?;
                    return Ok(None);
                }
                () = tokio::time::sleep(IDLE_INTERVAL) => {
                    report(DownloadEvent::Progress { downloaded, total });
                    continue;
                }
            };
            let Some(chunk) = chunk else { break };
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(e) => {
                    // The next mirror may go on from this file, so all writes must have ended
                    sync_written(&mut file).await?;
                    if looks_like_html(&head) {
                        break;
                    }
                    return Err(e).context("Error while downloading chunk");
                }
            };
            #[cfg(test)]
            tests::disk_takes(downloaded + chunk.len() as u64)?;
            file.write_all(&chunk).await.context("Failed to write chunk to file")?;
            downloaded += chunk.len() as u64;
            if downloaded - stored >= SYNC_STEP {
                sync_written(&mut file).await.context("Failed to write chunk to file")?;
                stored = downloaded;
            }
            head.extend(chunk.iter().take(SNIFF_LEN - head.len()));

            if last_report.elapsed() >= PROGRESS_INTERVAL {
                last_report = Instant::now();
                report(DownloadEvent::Progress { downloaded, total });
            }
            let wait = limit.take(chunk.len(), Instant::now());
            if !wait.is_zero() {
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    _ = &mut *cancel => {
                        sync_written(&mut file).await?;
                        return Ok(None);
                    }
                }
            }
        }
        sync_written(&mut file).await?;
        Ok(Some(()))
    }
    .await;
    if written.as_ref().is_err_and(|e| e.downcast_ref::<std::io::Error>().is_some()) {
        // A network mount takes in data that it then cannot store, which leaves holes in the rest
        let _ = file.flush().await;
        if stored == 0 || file.set_len(stored).await.is_err() {
            drop(file);
            let _ = tokio::fs::remove_file(path).await;
        }
    }
    if written?.is_none() {
        return Ok(None);
    }

    if looks_like_html(&head) {
        anyhow::bail!("web page instead of a comic");
    }
    if downloaded == 0 {
        anyhow::bail!("empty file");
    }
    Ok(Some(downloaded))
}

/// Whether a file's first bytes are the start of an HTML document
pub(crate) fn looks_like_html(head: &[u8]) -> bool {
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let head = head.trim_ascii_start().to_ascii_lowercase();
    head.starts_with(b"<!doctype") || head.starts_with(b"<html")
}

/// The parameters of a `Content-Disposition` header, by their name in lower case
fn parameters(header: &str) -> Vec<(String, String)> {
    let mut parts = vec![String::new()];
    let (mut quoted, mut escaped) = (false, false);
    for c in header.chars() {
        match c {
            '\\' if quoted && !escaped => {
                escaped = true;
                continue;
            }
            '"' if !escaped => quoted = !quoted,
            ';' if !quoted => parts.push(String::new()),
            c => parts.last_mut().unwrap().push(c),
        }
        escaped = false;
    }
    let pairs = parts.iter().filter_map(|part| part.split_once('='));
    pairs.map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string())).collect()
}

/// The value of a parameter such as `filename*`: `UTF-8'en'Saga%201.cbz` (RFC 5987)
fn extended(value: &str) -> Option<String> {
    let (charset, rest) = value.split_once('\'')?;
    let (_language, encoded) = rest.split_once('\'')?;
    let decoded = urlencoding::decode(encoded).ok()?;
    charset.eq_ignore_ascii_case("utf-8").then(|| decoded.into_owned())
}

/// Filename from the URL or the server's header, if it names a comic file. Both
/// are chosen by the server, so only a plain filename is taken from them.
fn comic_filename(url: &Url, disposition: Option<&str>) -> Option<String> {
    let comic_name = |raw: &str| {
        // `file_name` drops directories and rejects "." and ".."
        let name = safe_filename(Path::new(raw).file_name()?.to_str()?);
        let extension = Path::new(&name).extension()?.to_str()?.to_lowercase();
        COMIC_EXTENSIONS.contains(&extension.as_str()).then_some(name)
    };
    let from_url = || {
        let segment = url.path_segments()?.next_back()?;
        comic_name(&urlencoding::decode(segment).ok()?)
    };
    let from_header = || {
        let params = parameters(disposition?);
        let value = |name: &str| params.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str());
        let full = value("filename*").and_then(extended).and_then(|name| comic_name(&name));
        full.or_else(|| comic_name(value("filename")?))
    };
    from_url().or_else(from_header)
}

/// The unit for `bytes`, and its name
pub fn unit(bytes: u64) -> (u64, &'static str) {
    [(1 << 30, "GiB"), (1 << 20, "MiB"), (1 << 10, "KiB")].into_iter().find(|(unit, _)| bytes >= *unit).unwrap_or((1, "B"))
}

/// In units of `unit`, with few digits
pub fn amount_in(bytes: u64, unit: u64) -> String {
    let amount = bytes as f64 / unit as f64;
    let digits = if unit == 1 || amount >= 100.0 { 0 } else { 1 };
    format!("{amount:.digits$}")
}

/// As "12.4 MiB"
pub fn size(bytes: u64) -> String {
    let (unit, name) = unit(bytes);
    format!("{} {name}", amount_in(bytes, unit))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::archive::tests::{files_in, zip_of};
    use std::net::SocketAddr;

    #[test]
    fn downloads_share_the_speed_limit() {
        let (limit, now) = (SpeedLimit::default(), Instant::now());
        assert_eq!(limit.take(1 << 30, now), Duration::ZERO);
        limit.set(1000);
        assert_eq!(limit.take(500, now), Duration::from_millis(500));
        // Another download waits for the first one too
        assert_eq!(limit.take(500, now), Duration::from_secs(1));
        // What was not used is not saved up
        assert_eq!(limit.take(500, now + Duration::from_secs(60)), Duration::from_millis(500));
        limit.set(0);
        assert_eq!(limit.take(500, now), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_limited_download_is_slow_and_can_be_cancelled() {
        let dir = temp_dir();
        let page = crate::cbz::tests::page(64, 64, image::ImageFormat::Jpeg);
        let body = zip_of(&[("1.jpg", &page)]);
        let options = into_dir(&dir);
        options.limit.set(body.len() as u64 * 2);
        let start = Instant::now();
        assert!(matches!(download_with("a.cbz", &body, &options).await, Ok(Outcome::Saved(_))));
        assert!(start.elapsed() >= Duration::from_millis(450), "{:?}", start.elapsed());

        // It would take minutes. Quitting or a pause keeps what came in, unlike a cancel.
        options.limit.set(1);
        std::fs::remove_dir_all(&dir).unwrap();
        for keep in [false, true] {
            options.keep_partial.store(keep, Ordering::Relaxed);
            let file = attachment("b.cbz", &body);
            let base = serve_routes(&[("/", detail_page(&TWO_MIRRORS[..1]).into_bytes()), ("/one", file)], None).await.0;
            let (cancel, cancelled) = oneshot::channel();
            let client = http_client().unwrap();
            let stop = async {
                while !dir.exists() || files_in(&dir).iter().all(|(_, bytes)| bytes.is_empty()) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                drop(cancel);
            };
            let run = async { tokio::join!(download_comic(&client, &base, "B", &options, cancelled, &|_| {}), stop).0 };
            let ended = tokio::time::timeout(Duration::from_secs(5), run).await.expect("it did not stop");
            assert!(matches!(ended, Ok(Outcome::Cancelled)));
            let left = files_in(&dir);
            assert_eq!(left.len(), usize::from(keep));
            assert!(left.iter().all(|(name, bytes)| name.ends_with(".part") && !bytes.is_empty() && body.starts_with(bytes)));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_steps_after_the_transfer_are_reported_in_order() {
        let dir = temp_dir();
        let page = crate::cbz::tests::page(64, 64, image::ImageFormat::Jpeg);
        let file = attachment("a.cbz", &zip_of(&[("1.jpg", &page)]));
        let base = serve_routes(&[("/", detail_page(&TWO_MIRRORS[..1]).into_bytes()), ("/one", file)], None).await.0;
        let steps = Mutex::new(Vec::new());
        let report = |event| {
            if let DownloadEvent::Step(step) = event {
                steps.lock().unwrap().push(step);
            }
        };
        let (_cancel, cancelled) = oneshot::channel();
        download_comic(&http_client().unwrap(), &base, "A", &into_dir(&dir), cancelled, &report).await.unwrap();
        assert_eq!(*steps.lock().unwrap(), [Step::Packing, Step::Checking, Step::Moving]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sizes_have_few_digits() {
        for (bytes, expected) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1536, "1.5 KiB"),
            (13_002_342, "12.4 MiB"),
            (480 << 20, "480 MiB"),
            (5 << 28, "1.2 GiB"),
        ] {
            assert_eq!(size(bytes), expected);
        }
        // Both in the unit of the whole
        assert_eq!(amount_in(142 << 20, unit(480 << 20).0), "142");
        assert_eq!(amount_in(512 << 20, unit(2 << 30).0), "0.5");
    }

    /// A transfer at a time that the test decides
    struct Transfer {
        task: DownloadTask,
        now: Instant,
        bytes: u64,
        total: u64,
    }

    impl Transfer {
        fn new(offset: u64, total: u64) -> Self {
            let task = DownloadTask::new(1, "Saga".into(), String::new());
            let mut transfer = Self { task, now: Instant::now(), bytes: offset, total };
            transfer.start(offset);
            transfer
        }

        fn start(&mut self, offset: u64) {
            self.bytes = offset;
            let resume = Resume { part: "a.part".into(), url: String::new(), total: self.total };
            self.task.apply_at(DownloadEvent::Started { resume, offset }, self.now);
        }

        /// For `seconds` at `speed`, reported ten times a second
        fn run(&mut self, seconds: f64, speed: u64) {
            for _ in 0..(seconds * 10.0).round() as u32 {
                self.now += Duration::from_millis(100);
                self.bytes += speed / 10;
                self.task.apply_at(DownloadEvent::Progress { downloaded: self.bytes, total: self.total }, self.now);
            }
        }

        fn left(&self) -> Option<u64> {
            self.task.time_left().map(|t| t.as_secs_f64().round() as u64)
        }
    }

    fn close_to(speed: Option<f64>, expected: f64) -> bool {
        speed.is_some_and(|speed| (speed / expected - 1.0).abs() < 0.01)
    }

    #[test]
    fn speed_is_smoothed_over_the_last_seconds() {
        let mut t = Transfer::new(0, 100_000);
        t.run(1.9, 1000);
        assert_eq!((t.task.speed(), t.left()), (None, None), "too early to tell");
        t.run(0.1, 1000);
        assert!(close_to(t.task.speed(), 1000.0), "{:?}", t.task.speed());
        assert_eq!(t.left(), Some(98));

        // One burst hardly shows, but a lasting change does
        t.run(8.0, 1000);
        t.run(0.1, 10_000);
        assert!(t.task.speed().unwrap() < 1300.0);
        t.run(4.0, 3000);
        let speed = t.task.speed().unwrap();
        assert!((2000.0..2700.0).contains(&speed), "{speed}");
        t.run(20.0, 3000);
        assert!(close_to(t.task.speed(), 3000.0));

        // How often it is reported makes no difference
        let mut rare = Rate::new(t.now, 0);
        for second in 1..=8 {
            rare.add(t.now + Duration::from_secs(second), second * 500);
        }
        assert!(close_to(rare.speed(), 500.0));
        // Two reports at once
        rare.add(t.now + Duration::from_secs(8), 4500);
        assert!(close_to(rare.speed(), 500.0));
    }

    #[test]
    fn a_new_transfer_forgets_the_old_speed() {
        let mut t = Transfer::new(0, 1_000_000);
        t.run(5.0, 50_000);
        assert!(t.left().is_some());
        // The next mirror
        t.task.apply_at(DownloadEvent::Mirror { index: 1, state: MirrorState::Trying }, t.now);
        assert_eq!((t.task.speed(), t.left()), (None, None));
        // It goes on from the partial file, which did not come in now
        t.start(250_000);
        t.run(1.0, 1000);
        assert_eq!((t.task.speed(), t.left()), (None, None));
        t.run(1.0, 1000);
        assert!(close_to(t.task.speed(), 1000.0), "{:?}", t.task.speed());
        assert_eq!(t.left(), Some(748));
        // Nor does a retry start with it
        t.task.apply_at(DownloadEvent::Finished(Err(anyhow::anyhow!("offline"))), t.now);
        assert_eq!((t.task.speed(), t.left()), (None, None));
    }

    #[tokio::test]
    async fn a_stall_is_reported() {
        let dir = temp_dir();
        let (url, gate) = gated_server("Saga.cbz", b"0123456789").await;
        let (_cancel, cancelled) = oneshot::channel();
        let reports = Mutex::new(Vec::new());
        let report = |event| {
            if let DownloadEvent::Progress { downloaded, total } = event {
                let mut reports = reports.lock().unwrap();
                reports.push((downloaded, total));
                if reports.len() == 2 {
                    gate.send(true).unwrap();
                }
            }
        };
        let (client, options) = (http_client().unwrap(), into_dir(&dir));
        let download = download_comic(&client, &url, "Saga", &options, cancelled, &report);
        let outcome = tokio::time::timeout(Duration::from_secs(30), download).await.expect("no reports").unwrap();
        assert!(matches!(outcome, Outcome::Saved(_)));
        assert_eq!(reports.lock().unwrap()[..2], [(5, 10), (5, 10)]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_time_is_left_when_it_cannot_be_told() {
        let mut t = Transfer::new(0, 1_000_000);
        t.run(5.0, 1000);
        t.run(2.0, 0);
        assert!(t.left().is_some(), "a hiccup");
        t.run(1.0, 0);
        assert_eq!((t.task.speed(), t.left()), (None, None), "stalled");
        // Going on, the pause does not count
        t.run(2.2, 1000);
        assert!(close_to(t.task.speed(), 1000.0), "{:?}", t.task.speed());

        // The server did not say how much there is
        let mut t = Transfer::new(0, 0);
        t.run(5.0, 1000);
        assert!(close_to(t.task.speed(), 1000.0));
        assert_eq!(t.left(), None);
        // All of it is there
        let mut t = Transfer::new(0, 5000);
        t.run(5.0, 1000);
        assert_eq!(t.left(), None);
        // More than a day
        let mut t = Transfer::new(0, u64::MAX);
        t.run(5.0, 1000);
        assert_eq!(t.left(), None);
    }
    use std::sync::atomic::AtomicU32;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;
    use tokio::sync::watch;

    #[test]
    fn filename_comes_from_url() {
        let name = |path: &str| comic_filename(&Url::parse(&format!("https://h/{path}")).unwrap(), None);
        assert_eq!(name("dir/Batman%20%2316.cbr?token=a/b").as_deref(), Some("Batman #16.cbr"));
        assert_eq!(name("dls/no-extension"), None);
        assert_eq!(name(".cbz"), None);
    }

    #[test]
    fn filename_cannot_leave_directory() {
        for path in [
            "..%2F..%2F.config%2Fevil.cbz",
            "%2Fetc%2Fevil.cbz",
            "..%5C..%5Cevil.cbz",
            "%252E%252E%252Fevil.cbz",
            "%2E%2E",
            "..%2F..",
            "%2F",
            "",
        ] {
            let Some(name) = comic_filename(&Url::parse(&format!("https://h/{path}")).unwrap(), None) else { continue };
            assert_eq!(Path::new(&name).components().count(), 1, "{path} gave {name}");
            assert!(!name.contains(['/', '\\']) && name.ends_with(".cbz"), "{path} gave {name}");
        }
        let url = Url::parse("https://h/..%2F..%2F.config%2Fevil.cbz").unwrap();
        assert_eq!(comic_filename(&url, None).as_deref(), Some("evil.cbz"));
    }

    #[test]
    fn filename_comes_from_header_without_one_in_url() {
        let url = Url::parse("https://h/api/file/abc?download").unwrap();
        for (header, expected) in [
            (r#"attachment; filename="Saga 1.cbr""#, Some("Saga 1.cbr")),
            (r#"attachment; filename="../../evil.cbz""#, Some("evil.cbz")),
            (r#"attachment; filename="run.sh""#, None),
            ("attachment", None),
            ("attachment;FileName=Saga.cbz ; size=3", Some("Saga.cbz")),
            (r#"attachment; filename="Saga; Book One.zip"; size=3"#, Some("Saga; Book One.zip")),
            (r#"attachment; filename="The \"Saga\"; 1.cbz""#, Some("The Saga; 1.cbz")),
            // The full name wins, wherever it is, if it can be read
            (r#"attachment; filename="Saga_.pdf"; filename*=UTF-8''Saga%20%E2%80%93%201.pdf"#, Some("Saga – 1.pdf")),
            ("attachment; filename*=utf-8'en'a%3B%20b.cbz; filename=c.cbz", Some("a; b.cbz")),
            ("attachment; filename*=UTF-8''..%2F..%2Fevil.cbz", Some("evil.cbz")),
            (r#"attachment; filename*=UTF-8''%FF.cbz; filename="Saga.cbz""#, Some("Saga.cbz")),
            ("attachment; filename*=Saga.cbz", None),
        ] {
            assert_eq!(comic_filename(&url, Some(header)).as_deref(), expected, "{header}");
        }
    }

    /// Two books that the server gives the same file name, the first with a dead mirror
    /// if `broken`
    pub async fn two_books(broken: bool) -> String {
        let page = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n<h1>Saga</h1><ul>\
            <li>Saga Book 1 (2014) (841 MB) : <a href='{base}/getcomics.org/dls/1'>Mirror</a></li>\
            <li>Saga Book 3 (2019) (761 MB) : <a href='{base}/getcomics.org/dls/3'>Main Server</a></li></ul>";
        let first = if broken { response("404 Not Found", "", "").into_bytes() } else { attachment("Saga.cbz", b"one") };
        let third = attachment("Saga.cbz", b"three");
        let routes = [("/", page.as_bytes()), ("/getcomics.org/dls/1", &first), ("/getcomics.org/dls/3", &third)];
        serve_routes(&routes, None).await.0
    }

    #[tokio::test]
    async fn only_the_chosen_book_is_downloaded() {
        let get = async |base: &str, dir: &Path, book: Option<&str>| {
            let options = DownloadOptions { book: book.map(String::from), ..into_dir(dir) };
            let (_cancel, cancelled) = oneshot::channel();
            download_comic(&http_client().unwrap(), base, "Saga", &options, cancelled, &|_| {}).await
        };
        let dir = temp_dir();
        let base = two_books(false).await;
        let Outcome::Choose(groups) = get(&base, &dir, None).await.unwrap() else { panic!("took one") };
        assert_eq!(groups.len(), 2);
        assert_eq!(files_in(&dir), []);
        for group in &groups {
            assert!(matches!(get(&base, &dir, Some(&group.title)).await, Ok(Outcome::Saved(_))));
        }
        // Neither replaced the other
        let mut contents: Vec<_> = files_in(&dir).into_iter().map(|(_, content)| content).collect();
        contents.sort();
        assert_eq!(contents, [b"one".to_vec(), b"three".to_vec()]);
        assert!(get(&base, &dir, Some("Saga Book 2")).await.unwrap_err().to_string().contains("no longer lists"));
        std::fs::remove_dir_all(&dir).unwrap();

        // The mirror of another book is no way out
        let failed = get(&two_books(true).await, &dir, Some(&groups[0].title)).await;
        assert!(failed.unwrap_err().to_string().contains("HTTP 404"));
        assert_eq!(files_in(&dir), []);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_file_without_a_name_is_told_by_its_contents() {
        let page = detail_page(&[("Download now", "{base}/getcomics.org/dls/x")]);
        let pack = zip_of(&[("cover.jpg", b"0"), ("One.pdf", b"%PDF-1"), ("Two.pdf", b"%PDF-2")]);
        let one = zip_of(&[("1.jpg", b"1"), ("site.url", b"2")]);
        for (body, unzip, expected) in [
            (b"%PDF-1.4".to_vec(), true, vec!["T/T.pdf"]),
            (pack.clone(), true, vec!["T/One.pdf", "T/Two.pdf", "T/cover.jpg"]),
            (pack, false, vec!["T/T.zip"]),
            (one, true, vec!["T/T.cbz"]),
        ] {
            let mut file = format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
            file.extend(body);
            let routes = [("/", page.as_bytes()), ("/getcomics.org/dls/x", file.as_slice())];
            let (base, _) = serve_routes(&routes, None).await;
            let dir = temp_dir();
            let mut options = into_dir(&dir);
            options.config.auto_unzip = unzip;
            let (_cancel, cancelled) = oneshot::channel();
            download_comic(&http_client().unwrap(), &base, "T", &options, cancelled, &|_| {}).await.unwrap();
            let names: Vec<String> = files_in(&dir).into_iter().map(|(name, _)| name).collect();
            assert_eq!(names, expected);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn detects_html() {
        assert!(looks_like_html(b"<!DOCTYPE html>"));
        assert!(looks_like_html(b" \r\n\t<HtMl lang=en>"));
        assert!(looks_like_html(b"\xef\xbb\xbf<!doctype html>"));
        assert!(!looks_like_html(b"PK\x03\x04"));
        assert!(!looks_like_html(b""));
    }

    type Requests = Arc<Mutex<Vec<String>>>;

    /// Serves each response at its path, with `{base}` replaced by the server's
    /// address, and records the requests. The connection for `stall` stays open.
    pub async fn serve_routes<R: AsRef<[u8]>>(routes: &[(&str, R)], stall: Option<&str>) -> (String, Requests) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes: Vec<(String, Vec<u8>)> = routes
            .iter()
            .map(|(path, response)| {
                let response = response.as_ref();
                // Binary responses have no `{base}` in them
                let text = std::str::from_utf8(response).map(|t| t.replace("{base}", &base).into_bytes());
                (path.to_string(), text.unwrap_or_else(|_| response.to_vec()))
            })
            .collect();
        let stall = stall.map(String::from);
        let requests = Requests::default();
        tokio::spawn({
            let requests = requests.clone();
            async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let (routes, stall, requests) = (routes.clone(), stall.clone(), requests.clone());
                    tokio::spawn(async move {
                        let mut request = [0; 2048];
                        let n = socket.read(&mut request).await.unwrap();
                        let request = String::from_utf8_lossy(&request[..n]).into_owned();
                        let path = request.split(' ').nth(1).unwrap_or("").to_string();
                        requests.lock().unwrap().push(request);
                        if let Some((_, response)) = routes.iter().find(|(p, _)| *p == path) {
                            socket.write_all(response).await.unwrap();
                        }
                        if stall == Some(path) {
                            std::future::pending::<()>().await;
                        }
                    });
                }
            }
        });
        (base, requests)
    }

    fn response(status: &str, headers: &str, body: &str) -> String {
        format!("HTTP/1.1 {status}\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len())
    }

    /// A detail page with these (button text, link) pairs
    fn detail_page(links: &[(&str, &str)]) -> String {
        let buttons: String = links.iter().map(|(text, url)| format!("<a class='aio-red' href='{url}'>{text}</a>")).collect();
        // `{base}` is replaced after the length is counted, so no length is sent
        format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{buttons}")
    }

    /// Serves a detail page at `/`, and `file_response` at its download link.
    /// The connection for the file stays open when `stall` is set.
    async fn serve(file_response: &str, stall: bool) -> String {
        const FILE: &str = "/getcomics.org/dls/x.cbz";
        let page = detail_page(&[("Download now", "{base}/getcomics.org/dls/x.cbz")]);
        serve_routes(&[("/", page.as_str()), (FILE, file_response)], stall.then_some(FILE)).await.0
    }

    /// Until exactly `count` downloads have a partial file somewhere under `dir`
    pub async fn wait_for_parts(dir: &Path, count: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while files_in(dir).iter().filter(|(name, _)| name.ends_with(".part")).count() != count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never {count} partial files: {:?}", files_in(dir)));
    }

    /// Serves a comic page at every path but that of its file `name`, which
    /// stops halfway until `true` is sent
    pub async fn gated_server(name: &str, body: &[u8]) -> (String, watch::Sender<bool>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let page = detail_page(&[("Download now", "{base}/dls/x")]).replace("{base}", &base);
        let file = attachment(name, body);
        let half = file.len() - body.len() / 2;
        let (gate, open) = watch::channel(false);
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (page, file, mut open) = (page.clone(), file.clone(), open.clone());
                tokio::spawn(async move {
                    let mut request = [0; 2048];
                    let n = socket.read(&mut request).await.unwrap();
                    // The client may be gone, when cancelled
                    if request[..n].starts_with(b"GET /dls/x ") {
                        let _ = socket.write_all(&file[..half]).await;
                        let _ = open.wait_for(|open| *open).await;
                        let _ = socket.write_all(&file[half..]).await;
                    } else {
                        let _ = socket.write_all(page.as_bytes()).await;
                    }
                });
            }
        });
        (base, gate)
    }

    pub fn temp_dir() -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("baxter-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    type Files = Vec<(String, Vec<u8>)>;

    /// Download straight into `dir`, so that tests can watch the files there
    pub fn into_dir(dir: &Path) -> DownloadOptions {
        let config = AppConfig {
            output_dir: dir.to_str().unwrap().into(),
            use_local_staging: false,
            // Their "comics" are a few bytes of text
            verify_archives: false,
            strip_junk_files: false,
            ..AppConfig::default()
        };
        DownloadOptions { config, ..DownloadOptions::default() }
    }

    #[tokio::test]
    async fn resumes_a_partial_file_or_starts_over() {
        let partly =
            |range: &str, body: &str| response("206 Partial Content", &format!("Content-Range: bytes {range}\r\n"), body);
        let whole = response("200 OK", "", "PK12345");
        let refused = response("416 Range Not Satisfiable", "", "");
        let shorter = |range: &str| response("416 Range Not Satisfiable", &format!("Content-Range: {range}\r\n"), "no");
        // What the server says to a Range request, how many requests it takes, and the file
        for (ranged, requests_made, expected) in [
            (partly("3-6/7", "rest"), 1, "PK-rest"),
            (whole.clone(), 1, "PK12345"),
            (refused, 2, "PK12345"),
            (shorter("bytes */9"), 2, "PK12345"),
            (shorter("bytes */?"), 2, "PK12345"),
            // As long as what is there, but not as the file it is a part of
            (shorter("bytes */3"), 2, "PK12345"),
            // Another file, or another part of it
            (partly("3-8/9", "rest!!"), 2, "PK12345"),
            (partly("0-6/7", "PK12345"), 2, "PK12345"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let requests = Requests::default();
            tokio::spawn({
                let (requests, ranged, whole) = (requests.clone(), ranged.clone(), whole.clone());
                async move {
                    loop {
                        let (mut socket, _) = listener.accept().await.unwrap();
                        let mut request = [0; 2048];
                        let n = socket.read(&mut request).await.unwrap();
                        let request = String::from_utf8_lossy(&request[..n]).into_owned();
                        let answer = if request.contains("range: bytes=3-") { &ranged } else { &whole };
                        socket.write_all(answer.as_bytes()).await.unwrap();
                        requests.lock().unwrap().push(request);
                    }
                }
            });
            let dir = temp_dir();
            let part = dir.join("T.part");
            std::fs::write(&part, "PK-").unwrap();
            let url = format!("{base}/dls/x");
            let mut options = into_dir(&dir);
            options.resume = Some(Resume { part, url: url.clone(), total: 7 });
            let mirrors = [DownloadMirror { label: "Main Server".into(), url, source_type: SourceType::Direct }];
            let (_cancel, cancelled) = oneshot::channel();
            let offsets = Mutex::new(Vec::new());
            let report = |event| {
                if let DownloadEvent::Started { offset, resume } = event {
                    offsets.lock().unwrap().push((offset, resume.total));
                }
            };
            let client = http_client().unwrap();
            let result = download_from_mirrors(&client, &mirrors, "T", &options, cancelled, &report).await;
            assert_eq!(saved_size(result), 7, "{ranged}");
            assert_eq!(files_in(&dir), [("T/T.cbz".to_string(), expected.as_bytes().to_vec())], "{ranged}");
            assert_eq!(requests.lock().unwrap().len(), requests_made, "{ranged}");
            assert_eq!(*offsets.lock().unwrap(), [(if expected == "PK-rest" { 3 } else { 0 }, 7)]);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Options that work in `root/stage` or, not staged, in `root/out`
    fn staged_in(root: &Path, staged: bool) -> DownloadOptions {
        let mut options = into_dir(&root.join("out"));
        options.config.use_local_staging = staged;
        options.config.staging_dir = root.join("stage").to_str().unwrap().into();
        options
    }

    /// What is left in both directories, also empty folders
    fn leftovers(root: &Path) -> usize {
        ["out", "stage"].iter().filter_map(|dir| std::fs::read_dir(root.join(dir)).ok()).map(Iterator::count).sum()
    }

    /// Download from a page with a mirror for each of `answers`; also returns the requests to them
    async fn from_mirrors(answers: &[&str], options: &DownloadOptions) -> (Result<Outcome>, Vec<String>) {
        let paths: Vec<String> = (0..answers.len()).map(|n| format!("/m{n}")).collect();
        let links: Vec<String> = paths.iter().map(|path| format!("{{base}}{path}")).collect();
        let links: Vec<(&str, &str)> = links.iter().map(|link| ("Mirror", link.as_str())).collect();
        let page = detail_page(&links);
        let mut routes = vec![("/", page.as_str())];
        routes.extend(paths.iter().map(String::as_str).zip(answers.iter().copied()));
        let (url, requests) = serve_routes(&routes, None).await;
        let (_cancel, cancelled) = oneshot::channel();
        let result = download_comic(&http_client().unwrap(), &url, "T", options, cancelled, &|_| ()).await;
        let requests = requests.lock().unwrap()[1..].to_vec();
        (result, requests)
    }

    /// 3 of 7 bytes, then the connection closes
    const DROPPED: &str = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 7\r\n\r\nPK-";

    #[tokio::test]
    async fn a_dropped_transfer_goes_on_at_the_next_mirror() {
        let rest = response("206 Partial Content", "Content-Range: bytes 3-6/7\r\n", "rest");
        let other = response("200 OK", "", "PK12345");
        for staged in [false, true] {
            // An error or a web page in between, told by its header, writes nothing
            for (answers, expected) in [
                (vec![DROPPED, &rest], "PK-rest"),
                (vec![DROPPED, "HTTP/1.1 503 Busy\r\nContent-Length: 0\r\n\r\n", &rest], "PK-rest"),
                (vec![DROPPED, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\n\r\nhi", &rest], "PK-rest"),
                (vec![DROPPED, &other], "PK12345"),
            ] {
                let root = temp_dir();
                let (result, requests) = from_mirrors(&answers, &staged_in(&root, staged)).await;
                assert_eq!(saved_size(result), 7);
                assert!(!requests[0].contains("range:"));
                assert!(requests[1..].iter().all(|r| r.contains("range: bytes=3-")), "{requests:?}");
                assert_eq!(files_in(&root), [("out/T/T.cbz".to_string(), expected.as_bytes().to_vec())]);
                assert_eq!(leftovers(&root), 1);
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn a_written_web_page_deletes_the_partial_file() {
        let good = response("200 OK", "", "PK12345");
        for before in [
            // Only told by its first bytes, so it took the place of the partial file
            vec![DROPPED, "HTTP/1.1 200 OK\r\nContent-Length: 15\r\n\r\n<!DOCTYPE html>"],
            vec!["HTTP/1.1 200 OK\r\nContent-Length: 15\r\n\r\n<!DOCTYPE html>"],
            // Also if the connection broke
            vec!["HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n<!DOCTYPE html>"],
        ] {
            let root = temp_dir();
            let answers: Vec<&str> = before.iter().copied().chain([good.as_str()]).collect();
            let (result, requests) = from_mirrors(&answers, &staged_in(&root, true)).await;
            assert_eq!(saved_size(result), 7);
            assert!(!requests.last().unwrap().contains("range:"), "{before:?}");
            assert_eq!(files_in(&root), [("out/T/T.cbz".to_string(), b"PK12345".to_vec())]);
            assert_eq!(leftovers(&root), 1);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn no_partial_file_is_left_when_every_mirror_fails() {
        for staged in [false, true] {
            for last in [DROPPED, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n", ""] {
                let root = temp_dir();
                let (result, _) = from_mirrors(&[DROPPED, last], &staged_in(&root, staged)).await;
                assert!(result.unwrap_err().to_string().starts_with("All 2 mirrors failed"));
                assert_eq!(leftovers(&root), 0, "{last}");
                std::fs::remove_dir_all(root).unwrap();
            }
            // Nor beside the links for a browser
            let root = temp_dir();
            let page = detail_page(&[TWO_MIRRORS[0], ("Mediafire", "https://www.mediafire.com/file/abc")]);
            let (url, _) = serve_routes(&[("/", page.as_str()), ("/one", DROPPED)], None).await;
            let (_cancel, cancelled) = oneshot::channel();
            let options = staged_in(&root, staged);
            let result = download_comic(&http_client().unwrap(), &url, "T", &options, cancelled, &|_| ()).await;
            assert!(matches!(result.unwrap(), Outcome::LinksSaved(_)));
            assert_eq!(leftovers(&root), 1);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    /// Downloads of each kind that is worked on in its own way: file name and bytes
    fn to_process() -> Vec<(&'static str, Vec<u8>)> {
        let page = crate::cbz::tests::page(64, 64, image::ImageFormat::Jpeg);
        let junk = zip_of(&[("1.jpg", &page), ("Thumbs.db", b"x")]);
        let pack = zip_of(&[("One.cbz", &junk), ("Two.cbz", &junk)]);
        // The last is a zip under another name
        vec![("a.cbz", junk.clone()), ("a.zip", pack), ("a.cbr", junk)]
    }

    #[tokio::test]
    async fn quitting_while_processing_keeps_the_download() {
        for (name, body) in to_process() {
            for (staged, quit) in [(false, true), (true, true), (true, false)] {
                let link = format!("/getcomics.org/dls/{name}");
                let page = detail_page(&[("Download now", &format!("{{base}}{link}"))]);
                let file = attachment(name, &body);
                let (url, _) = serve_routes(&[("/", page.as_bytes()), (&link, &file)], None).await;
                let root = temp_dir();
                let mut options = staged_in(&root, staged);
                options.config.verify_archives = true;
                options.config.strip_junk_files = true;
                let (cancel, cancelled) = oneshot::channel();
                let (cancel, kept) = (Mutex::new(Some(cancel)), Mutex::new(None));
                let report = |event| match event {
                    DownloadEvent::Started { resume, .. } => *kept.lock().unwrap() = Some(resume),
                    DownloadEvent::Extracting { .. } => {
                        options.keep_partial.store(quit, Ordering::Relaxed);
                        drop(cancel.lock().unwrap().take());
                    }
                    _ => {}
                };
                let client = http_client().unwrap();
                let result = download_comic(&client, &url, "T", &options, cancelled, &report).await;
                assert_eq!(result.unwrap(), Outcome::Cancelled);
                if !quit {
                    assert_eq!(leftovers(&root), 0, "{name}");
                    std::fs::remove_dir_all(root).unwrap();
                    continue;
                }
                let resume = kept.into_inner().unwrap().unwrap();
                assert_eq!(std::fs::read(&resume.part).unwrap(), body, "{name}");
                assert_eq!((files_in(&root).len(), resume.staged(&options.config)), (1, Some(true)), "{name}");
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    /// Once the work on the file has begun, a cancel may come too late, but nothing is lost
    #[tokio::test]
    async fn quitting_after_processing_began_loses_nothing() {
        let page = crate::cbz::tests::page(64, 64, image::ImageFormat::Jpeg);
        let body = zip_of(&[("1.jpg", &page)]);
        let file = attachment("a.cbz", &body);
        let (url, _) = serve_routes(&[("/", detail_page(&TWO_MIRRORS[..1]).into_bytes()), ("/one", file)], None).await;
        for _ in 0..10 {
            let dir = temp_dir();
            let options = into_dir(&dir);
            let (cancel, cancelled) = oneshot::channel();
            let cancel = Mutex::new(Some(cancel));
            let report = |event| {
                if let DownloadEvent::Step(Step::Packing) = event {
                    options.keep_partial.store(true, Ordering::Relaxed);
                    drop(cancel.lock().unwrap().take());
                }
            };
            let ended = download_comic(&http_client().unwrap(), &url, "A", &options, cancelled, &report).await.unwrap();
            assert!(matches!(ended, Outcome::Cancelled | Outcome::Saved(_)), "{ended:?}");
            let left = files_in(&dir);
            assert!(left.len() == 1 && left[0].1 == body, "{ended:?}: {} files", left.len());
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// As above, but only once the original has been replaced by what was made of it
    #[test]
    fn quitting_late_in_processing_keeps_the_original() {
        for (name, body) in to_process() {
            for quit in [true, false] {
                let root = temp_dir();
                let mut options = staged_in(&root, true);
                options.config.verify_archives = true;
                options.config.strip_junk_files = true;
                let (dir, _lock) = Staging::create(&options.config.staging_root()).unwrap();
                let (file, part) = (dir.join(name), dir.join("a.part"));
                std::fs::write(&file, &body).unwrap();
                let keep_partial = Arc::new(AtomicBool::new(quit));
                let staging = Staging { path: dir.clone(), keep: false, part: part.clone(), keep_partial, lock: None };
                let rules = Rules { unzip: true, convert_cbr: true, extractor: None, clean: true, verify: true, spare: None };
                let seen = AtomicBool::new(false);
                let cancelled = || seen.fetch_or(part.exists(), Ordering::Relaxed) || part.exists();
                let result = put_away(
                    &file,
                    &options.config,
                    Labels { folder: "a", stem: "a", xml: None },
                    rules,
                    staging,
                    cancelled,
                    |_| {},
                );
                assert!(matches!(result, Err(archive::Failure::Cancelled)), "{name}: {result:?}");
                assert!(seen.into_inner(), "{name}");
                if quit {
                    assert_eq!(files_in(&dir).len(), 1, "{name}");
                    assert_eq!(std::fs::read(&part).unwrap(), body, "{name}");
                } else {
                    assert_eq!(leftovers(&root), 0, "{name}");
                }
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    /// Ended before the original was back at its partial file, or with what was made of it beside that
    #[test]
    fn a_start_finds_the_download_that_was_worked_on() {
        let root = temp_dir();
        let config = staged_in(&root, true).config;
        // The second is where an earlier setting staged
        for (n, stage) in ["stage", "old"].into_iter().enumerate() {
            for (m, (whole, state, kept)) in [
                ("a.cbz", State::Downloading, true),
                ("a/a.cbz", State::Downloading, true),
                ("a.part", State::Downloading, true),
                ("a.cbz", State::Cancelled, false),
            ]
            .into_iter()
            .enumerate()
            {
                let dir = root.join(stage).join(format!("baxter-{n}-{m}"));
                std::fs::create_dir_all(dir.join("a")).unwrap();
                std::fs::write(dir.join("a/half.cbz"), "made").unwrap();
                std::fs::write(dir.join(whole), "original").unwrap();
                let part = dir.join("a.part");
                let entry = Entry { part: Some(part.clone()), total_bytes: 8, state, ..Entry::default() };
                sweep(&config, std::slice::from_ref(&entry));
                if kept {
                    assert_eq!(files_in(&dir), [("a.part".to_string(), b"original".to_vec())], "{stage} {whole}");
                    assert!(entry.resume().is_some());
                    std::fs::remove_dir_all(&dir).unwrap();
                } else {
                    assert!(!part.exists());
                }
            }
        }
        // Never in a directory of the user's
        let theirs = root.join("out/baxter-comics");
        std::fs::create_dir_all(&theirs).unwrap();
        std::fs::write(theirs.join("a.part"), "x").unwrap();
        std::fs::write(theirs.join("b.cbz"), "x").unwrap();
        sweep(&config, &[Entry { part: Some(theirs.join("a.part")), total_bytes: 1, ..Entry::default() }]);
        assert_eq!(files_in(&theirs).len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn the_size_is_known_once_all_is_there() {
        let root = temp_dir();
        let (url, _) = serve_routes(&[("/x.cbz", "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nPK12345")], None).await;
        let mirrors =
            [DownloadMirror { label: "Main Server".into(), url: format!("{url}/x.cbz"), source_type: SourceType::Direct }];
        let (_cancel, cancelled) = oneshot::channel();
        let totals = Mutex::new(Vec::new());
        let report = |event| {
            if let DownloadEvent::Started { resume, .. } = event {
                totals.lock().unwrap().push(resume.total);
            }
        };
        let client = http_client().unwrap();
        let result = download_from_mirrors(&client, &mirrors, "T", &staged_in(&root, true), cancelled, &report).await;
        assert_eq!((saved_size(result), totals.into_inner().unwrap()), (7, vec![0, 7]));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_original_stays_until_an_unreadable_comic_is_moved_out() {
        let bzip2 = &include_bytes!("../tests/fixtures/bzip2.cbz")[..];
        let mut zip = zip::ZipWriter::new_append(std::io::Cursor::new(bzip2.to_vec())).unwrap();
        zip.start_file("Thumbs.db", zip::write::SimpleFileOptions::default()).unwrap();
        let body = zip.finish().unwrap().into_inner();
        let root = temp_dir();
        let options = staged_in(&root, true);
        let config = AppConfig { verify_archives: true, strip_junk_files: true, ..options.config };
        std::fs::create_dir_all(root.join("out")).unwrap();
        let (dir, lock) = Staging::create(&config.staging_root()).unwrap();
        let (file, part) = (dir.join("a.cbz"), dir.join("a.part"));
        std::fs::write(&file, &body).unwrap();
        let staging = Staging { path: dir.clone(), keep: false, part: part.clone(), keep_partial: Arc::default(), lock };
        let rules = Rules { unzip: true, convert_cbr: true, extractor: None, clean: true, verify: true, spare: None };
        let copies = Arc::new(AtomicU64::new(0));
        let seen = copies.clone();
        let copied = move |_: &Path| {
            assert_eq!(std::fs::read(&part).unwrap(), body);
            seen.fetch_add(1, Ordering::Relaxed);
        };
        archive::tests::OTHER_DEVICE.set(Some((root.join("out"), Box::new(copied))));
        let result = put_away(&file, &config, Labels { folder: "a", stem: "a", xml: None }, rules, staging, || false, |_| {});
        archive::tests::OTHER_DEVICE.set(None);
        assert!(matches!(result, Err(archive::Failure::Local(_))), "{result:?}");
        assert_eq!(copies.load(Ordering::Relaxed), 1);
        assert!(root.join("out/a.cbz").is_file() && !dir.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The comics folder is on another file system, and the app quits during the copy to it
    #[tokio::test]
    async fn quitting_while_copying_goes_on_without_another_download() {
        for (name, body) in to_process() {
            // Quits after this many steps, of one for each comic; 0 never does
            for (steps, strip, xml) in [
                (0, true, None),
                (1, true, Some("<ComicInfo/>")),
                (1, false, Some("<ComicInfo/>")),
                (1, false, None),
                (2, true, None),
            ] {
                let case = format!("{name} {steps} {strip} {xml:?}");
                let root = temp_dir();
                let mut options = staged_in(&root, true);
                options.config.verify_archives = true;
                options.config.strip_junk_files = strip;
                let (dir, lock) = Staging::create(&options.config.staging_root()).unwrap();
                let (file, part) = (dir.join(name), dir.join("a.part"));
                std::fs::write(&file, &body).unwrap();
                let quit = options.keep_partial.clone();
                let staging = Staging { path: dir.clone(), keep: false, part: part.clone(), keep_partial: quit.clone(), lock };
                let rules = Rules { unzip: true, convert_cbr: true, extractor: None, clean: true, verify: true, spare: None };
                let left = std::cell::Cell::new(steps);
                let (original, whole) = (part.clone(), body.clone());
                let copied = move |copy: &Path| {
                    // Even if the copy never ends, both are there for the next start
                    assert!(copy.is_file());
                    assert_eq!(std::fs::read(&original).unwrap(), whole);
                    left.set(left.get() - 1);
                    if left.get() == 0 {
                        quit.store(true, Ordering::Relaxed);
                    }
                };
                archive::tests::OTHER_DEVICE.set(Some((root.join("out"), Box::new(copied))));
                let result =
                    put_away(&file, &options.config, Labels { folder: "a", stem: "a", xml }, rules, staging, || false, |_| {});
                archive::tests::OTHER_DEVICE.set(None);
                let comics = if name == "a.zip" { 2 } else { 1 };
                let out = || files_in(&root.join("out"));
                if steps == 0 || steps > comics {
                    assert!(result.is_ok(), "{case}: {result:?}");
                    assert_eq!((out().len(), dir.exists()), (comics as usize, false), "{case}");
                    std::fs::remove_dir_all(root).unwrap();
                    continue;
                }
                assert!(matches!(result, Err(archive::Failure::Cancelled)), "{case}: {result:?}");
                // Nothing half-written, and in staging only what was downloaded
                assert_eq!(out().len(), steps as usize - 1, "{case}");
                assert_eq!(files_in(&dir), [("a.part".to_string(), body.clone())], "{case}");

                // The next start
                options.keep_partial = Arc::default();
                let total = body.len() as u64;
                let entry = Entry { part: Some(part.clone()), total_bytes: total, ..Entry::default() };
                sweep(&options.config, std::slice::from_ref(&entry));
                let whole =
                    format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\n\r\n");
                let link = format!("/{name}");
                let (base, requests) = serve_routes(&[(&link, &whole)], None).await;
                let url = format!("{base}{link}");
                options.resume = Some(Resume { url: url.clone(), ..entry.resume().unwrap() });
                let mirrors = [DownloadMirror { label: "Main Server".into(), url, source_type: SourceType::Direct }];
                let (_cancel, cancelled) = oneshot::channel();
                let client = http_client().unwrap();
                let result = download_from_mirrors(&client, &mirrors, "T", &options, cancelled, &|_| ()).await;
                assert_eq!(saved_size(result), total, "{case}");
                let requests = requests.lock().unwrap();
                assert!(requests.len() == 1 && requests[0].contains(&format!("range: bytes={total}-")), "{case}: {requests:?}");
                // One that was copied before is not there twice
                let names: Vec<String> = out().into_iter().map(|(name, _)| name).collect();
                let expected = if comics == 2 { vec!["a/One.cbz", "a/Two.cbz"] } else { vec!["a/a.cbz"] };
                assert_eq!((names, dir.exists()), (expected.into_iter().map(String::from).collect(), false), "{case}");
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn a_whole_partial_file_is_not_downloaded_again() {
        let whole = "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */7\r\nContent-Length: 4\r\n\r\nnope";
        for staged in [false, true] {
            // Without a total the server did not say how much there is
            for total in [7, 0] {
                let root = temp_dir();
                let mut options = staged_in(&root, staged);
                let config = &options.config;
                let (dir, _lock) = Staging::create(&if staged { config.staging_root() } else { config.output_path() }).unwrap();
                let part = dir.join("Saga 1.part");
                std::fs::write(&part, "PK12345").unwrap();
                let (base, requests) = serve_routes(&[("/x", whole)], None).await;
                let url = format!("{base}/x");
                options.resume = Some(Resume { part, url: url.clone(), total });
                let mirrors = [DownloadMirror { label: "Main Server".into(), url, source_type: SourceType::Direct }];
                let (_cancel, cancelled) = oneshot::channel();
                let started = Mutex::new(Vec::new());
                let report = |event| {
                    if let DownloadEvent::Started { resume, offset } = event {
                        started.lock().unwrap().push((offset, resume.total));
                    }
                };
                let client = http_client().unwrap();
                let result = download_from_mirrors(&client, &mirrors, "T", &options, cancelled, &report).await;
                assert_eq!(saved_size(result), 7);
                // Named as before, though this answer has no name
                assert_eq!(files_in(&root), [("out/Saga 1/Saga 1.cbz".to_string(), b"PK12345".to_vec())]);
                assert_eq!((requests.lock().unwrap().len(), leftovers(&root)), (1, 1));
                assert_eq!(*started.lock().unwrap(), [(7, 7)]);
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn quitting_keeps_the_partial_file_in_staging() {
        for staged in [false, true] {
            let url = serve("HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nPK", true).await;
            let root = temp_dir();
            let mut options = into_dir(&root.join("out"));
            options.config.use_local_staging = staged;
            options.config.staging_dir = root.join("stage").to_str().unwrap().into();
            let (cancel, cancelled) = oneshot::channel();
            let started = Arc::new(Mutex::new(None));
            let task = tokio::spawn({
                let (options, started) = (options.clone(), started.clone());
                async move {
                    let report = |event| {
                        if let DownloadEvent::Started { resume, .. } = event {
                            *started.lock().unwrap() = Some(resume);
                        }
                    };
                    download_comic(&http_client().unwrap(), &url, "T", &options, cancelled, &report).await
                }
            });
            let resume = loop {
                if let Some(resume) = started.lock().unwrap().clone().filter(|r| r.part.exists()) {
                    break resume;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            };
            options.keep_partial.store(true, Ordering::Relaxed);
            drop(cancel);
            assert_eq!(task.await.unwrap().unwrap(), Outcome::Cancelled);
            assert!(resume.part.is_file() && resume.staged(&options.config) == Some(true));

            // A path from elsewhere is never deleted
            let other = root.join("keep.part");
            std::fs::write(&other, "x").unwrap();
            Resume { part: other.clone(), ..resume.clone() }.discard(&options.config);
            assert!(other.exists());
            resume.discard(&options.config);
            assert!(!resume.part.parent().unwrap().exists());
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    /// Returns the result and the files left in the download directory
    async fn download(client: &Client, url: &str) -> (Result<Outcome>, Files) {
        let dir = temp_dir();
        let (_cancel, cancelled) = oneshot::channel();
        let result = download_comic(client, url, "T", &into_dir(&dir), cancelled, &|_| ()).await;
        let files = files_in(&dir);
        std::fs::remove_dir_all(dir).unwrap();
        (result, files)
    }

    /// What was saved, leaving out where
    fn saved_size(result: Result<Outcome>) -> u64 {
        match result.unwrap() {
            Outcome::Saved(saved) => saved.size,
            other => panic!("{other:?}"),
        }
    }

    async fn run(file_response: &str) -> (Result<Outcome>, Files) {
        download(&http_client().unwrap(), &serve(file_response, false).await).await
    }

    #[tokio::test]
    async fn saves_file() {
        let (result, files) = run("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nPK123").await;
        assert_eq!(saved_size(result), 5);
        assert_eq!(files, [("x/x.cbz".to_string(), b"PK123".to_vec())]);
    }

    #[tokio::test]
    async fn tags_a_cbz_and_survives_a_failed_lookup() {
        let zip = zip_of(&[("1.jpg", b"page")]);
        let mut file = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", zip.len()).into_bytes();
        file.extend(&zip);
        for (name, status, tagged) in [("x.cbz", "200 OK", true), ("x.cbz", "429 Slow", false), ("x.cbr", "200 OK", true)] {
            let link = format!("/getcomics.org/dls/{name}");
            let page = detail_page(&[("Download now", &format!("{{base}}{link}"))]);
            let routes = [("/", page.as_bytes()), (link.as_str(), &file)];
            let url = serve_routes(&routes, None).await.0;
            let dir = temp_dir();
            let (vine, _) = comicvine::tests::mock(status).await;
            let mut options = into_dir(&dir);
            options.config.use_local_staging = true;
            options.config.staging_dir = dir.join("staging").to_str().unwrap().into();
            options.tag = Some(Lookup { vine, hint: None });
            let (_cancel, cancelled) = oneshot::channel();
            let client = http_client().unwrap();
            let result = download_comic(&client, &url, "Saga #3 (2012)", &options, cancelled, &|_| ()).await;
            let Outcome::Saved(saved) = result.unwrap() else { panic!("not saved") };
            let bytes = std::fs::read(saved.folder.join("x.cbz")).unwrap();
            let has_xml = bytes.windows(13).any(|w| w == b"ComicInfo.xml");
            assert_eq!((has_xml, saved.note.is_none()), (tagged, tagged), "{:?}", saved.note);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn rejects_html_and_broken_downloads() {
        for response in [
            "HTTP/1.1 200 OK\r\nContent-Type: Text/HTML; charset=utf-8\r\nContent-Length: 2\r\n\r\nhi",
            "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: 8\r\n\r\n\n <html> ",
            // Connection closes before the promised length
            "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nPK",
            "HTTP/1.1 500 Oops\r\nContent-Length: 0\r\n\r\n",
        ] {
            let (result, files) = run(response).await;
            assert!(result.is_err(), "{response}");
            assert!(files.is_empty(), "{response} left {files:?}");
        }
    }

    #[tokio::test]
    async fn cancel_removes_partial_file() {
        let url = serve("HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nPK", true).await;
        let dir = temp_dir();
        let (cancel, cancelled) = oneshot::channel();
        let task = tokio::spawn({
            let options = into_dir(&dir);
            async move { download_comic(&http_client().unwrap(), &url, "T", &options, cancelled, &|_| ()).await }
        });
        wait_for_parts(&dir, 1).await;

        drop(cancel);
        assert_eq!(task.await.unwrap().unwrap(), Outcome::Cancelled);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    const TWO_MIRRORS: [(&str, &str); 2] = [("Main Server", "{base}/one"), ("Mirror", "{base}/two")];

    #[tokio::test]
    async fn falls_back_to_next_mirror() {
        let page = detail_page(&TWO_MIRRORS);
        let good = response("200 OK", "", "PK123");
        for bad in [
            response("403 Forbidden", "", ""),
            response("200 OK", "Content-Type: text/html\r\n", "Just a moment..."),
            // Only found to be a web page once it is in the .part file
            response("200 OK", "", "<!DOCTYPE html>"),
            // Cut off, or no response at all
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 50\r\n\r\nPK".into(),
            String::new(),
        ] {
            let routes = [("/", page.as_str()), ("/one", &bad), ("/two", &good)];
            let (url, requests) = serve_routes(&routes, None).await;
            let (result, files) = download(&http_client().unwrap(), &url).await;
            assert_eq!(saved_size(result), 5, "{bad}");
            assert_eq!(files, [("T/T.cbz".to_string(), b"PK123".to_vec())], "{bad}");
            assert_eq!(requests.lock().unwrap().len(), 3);
        }
    }

    #[tokio::test]
    async fn falls_back_after_timeout() {
        let page = detail_page(&TWO_MIRRORS);
        let good = response("200 OK", "", "PK123");
        // No headers at all, then headers and part of the body
        for slow in ["", "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nPK"] {
            let routes = [("/", page.as_str()), ("/one", slow), ("/two", &good)];
            let (url, _) = serve_routes(&routes, Some("/one")).await;
            let client = Client::builder().read_timeout(Duration::from_millis(300)).build().unwrap();
            let (result, files) = download(&client, &url).await;
            assert_eq!(saved_size(result), 5);
            assert_eq!(files.len(), 1);
        }
    }

    #[tokio::test]
    async fn saves_external_links_when_direct_mirrors_fail() {
        let page = detail_page(&[TWO_MIRRORS[0], TWO_MIRRORS[1], ("Mediafire", "https://www.mediafire.com/file/abc")]);
        let routes =
            [("/", page.as_str()), ("/one", &response("403 Forbidden", "", "")), ("/two", &response("404 Not Found", "", ""))];
        let (url, _) = serve_routes(&routes, None).await;
        let (result, files) = download(&http_client().unwrap(), &url).await;

        let [(name, content)] = &files[..] else { panic!("{files:?}") };
        assert_eq!(name, "T_links.txt");
        assert!(matches!(result.unwrap(), Outcome::LinksSaved(path) if path.ends_with(name)));
        let content = String::from_utf8(content.clone()).unwrap();
        for part in ["Title: T", "Mediafire: https://www.mediafire.com/file/abc", "Main Server: HTTP 403", "Mirror: HTTP 404"] {
            assert!(content.contains(part), "{part} is not in {content}");
        }
    }

    #[tokio::test]
    async fn total_failure_names_every_mirror() {
        let page = detail_page(&TWO_MIRRORS);
        let routes =
            [("/", page.as_str()), ("/one", &response("403 Forbidden", "", "")), ("/two", &response("404 Not Found", "", ""))];
        let (url, _) = serve_routes(&routes, None).await;
        let (result, files) = download(&http_client().unwrap(), &url).await;
        assert_eq!(result.unwrap_err().to_string(), "All 2 mirrors failed (Main Server: HTTP 403; Mirror: HTTP 404)");
        assert!(files.is_empty());

        let (url, _) = serve_routes(&[("/", &detail_page(&[]))], None).await;
        let (result, _) = download(&http_client().unwrap(), &url).await;
        assert!(result.unwrap_err().to_string().contains("No download mirrors"));
    }

    #[tokio::test]
    async fn cancel_stops_fallback() {
        let page = detail_page(&TWO_MIRRORS);
        let routes = [
            ("/", page.as_str()),
            ("/one", "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nPK"),
            ("/two", &response("200 OK", "", "PK123")),
        ];
        let (url, requests) = serve_routes(&routes, Some("/one")).await;
        let dir = temp_dir();
        let (cancel, cancelled) = oneshot::channel();
        let task = tokio::spawn({
            let options = into_dir(&dir);
            async move { download_comic(&http_client().unwrap(), &url, "T", &options, cancelled, &|_| ()).await }
        });
        wait_for_parts(&dir, 1).await;

        cancel.send(()).unwrap();
        assert_eq!(task.await.unwrap().unwrap(), Outcome::Cancelled);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert!(!requests.lock().unwrap().iter().any(|r| r.starts_with("GET /two")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn saves_link_of_unknown_host_behind_redirect() {
        let landing = response("200 OK", "Content-Type: text/html\r\n", "host");
        let (host, _) = serve_routes(&[("/f", &landing)], None).await;
        let other = host.replace("127.0.0.1", "localhost");
        let redirect = response("302 Found", &format!("Location: {other}/f\r\n"), "");
        let page = detail_page(&[("Main Server", "{base}/dls/x")]);
        let (url, _) = serve_routes(&[("/", &page), ("/dls/x", &redirect)], None).await;

        let (result, files) = download(&http_client().unwrap(), &url).await;
        assert!(matches!(result.unwrap(), Outcome::LinksSaved(_)));
        let content = String::from_utf8(files[0].1.clone()).unwrap();
        assert!(content.contains(&format!("Main Server: {other}/f\n")), "{content}");
    }

    /// Pixeldrain's address is pointed at the local server
    #[tokio::test]
    async fn redirects_keep_referer_and_reach_pixeldrain_api() {
        for (api_response, saved) in [
            (response("200 OK", "Content-Disposition: attachment; filename=\"a.cbr\"\r\n", "Rar!"), true),
            (response("403 Forbidden", "", ""), false),
        ] {
            let routes = [
                ("/u/abc", &*response("200 OK", "Content-Type: text/html\r\n", "viewer")),
                ("/api/file/abc?download", &api_response),
            ];
            let (pixeldrain, requests) = serve_routes(&routes, None).await;
            let pixeldrain: SocketAddr = pixeldrain.strip_prefix("http://").unwrap().parse().unwrap();
            let viewer = format!("http://pixeldrain.com:{}/u/abc", pixeldrain.port());
            let redirect = response("302 Found", &format!("Location: {viewer}\r\n"), "");
            let page = detail_page(&[("Main Server", "{base}/dlds/x")]);
            let (url, _) = serve_routes(&[("/", &page), ("/dlds/x", &redirect)], None).await;

            let client = Client::builder().no_proxy().referer(false).resolve("pixeldrain.com", pixeldrain).build().unwrap();
            let (result, files) = download(&client, &url).await;

            let requests = requests.lock().unwrap();
            assert!(requests[1].starts_with("GET /api/file/abc?download "), "{requests:?}");
            // The other host gets the site as Referer, not the redirecting link
            for request in requests.iter() {
                assert!(request.contains("referer: https://getcomics.org/\r\n"), "{request}");
            }
            if saved {
                assert_eq!(saved_size(result), 4);
                assert_eq!(files, [("a/a.cbr".to_string(), b"Rar!".to_vec())]);
            } else {
                assert!(matches!(result.unwrap(), Outcome::LinksSaved(_)));
                let content = String::from_utf8(files[0].1.clone()).unwrap();
                assert!(content.contains(&format!("Main Server: {viewer}\n")), "{content}");
                assert!(content.contains("Main Server: HTTP 403"), "{content}");
            }
        }
    }

    /// A response whose body is a file called `name`
    pub fn attachment(name: &str, body: &[u8]) -> Vec<u8> {
        let head = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        [head.as_bytes(), body].concat()
    }

    #[test]
    fn folder_name_stays_inside() {
        for (file, folder) in [("Saga 1.cbz", "Saga 1"), ("...cbz", "download"), ("a.b.zip", "a.b")] {
            assert_eq!(folder_name(Path::new(file)), folder);
        }
    }

    #[tokio::test]
    async fn corrupt_zip_falls_back_to_next_mirror() {
        let page = detail_page(&TWO_MIRRORS).into_bytes();
        let bad = attachment("p.zip", b"PK not really");
        let good = attachment("p.zip", &zip_of(&[("One.cbz", b"1"), ("Two.cbz", b"2")]));
        let (url, _) = serve_routes(&[("/", page), ("/one", bad), ("/two", good)], None).await;
        let dir = temp_dir();
        let (_cancel, cancelled) = oneshot::channel();
        let states = Mutex::new(Vec::new());
        let result = download_comic(&http_client().unwrap(), &url, "T", &into_dir(&dir), cancelled, &|event| {
            if let DownloadEvent::Mirror { state, .. } = event {
                states.lock().unwrap().push(state);
            }
        })
        .await;

        let Outcome::Saved(saved) = result.unwrap() else { panic!("not saved") };
        assert_eq!((saved.folder, saved.files), (dir.join("p"), Some(2)));
        assert!(matches!(&states.lock().unwrap()[1], MirrorState::Failed(r) if r.starts_with("corrupt zip")));
        let names: Vec<String> = files_in(&dir).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["p/One.cbz", "p/Two.cbz"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn cancel_as_unpacking_starts_removes_zip() {
        let page = detail_page(&TWO_MIRRORS[..1]).into_bytes();
        let zip = attachment("p.zip", &zip_of(&[("One.cbz", b"1")]));
        let (url, _) = serve_routes(&[("/", page), ("/one", zip)], None).await;
        let dir = temp_dir();
        let (cancel, cancelled) = oneshot::channel();
        let cancel = Mutex::new(Some(cancel));
        let result = download_comic(&http_client().unwrap(), &url, "T", &into_dir(&dir), cancelled, &|event| {
            if let DownloadEvent::Extracting { .. } = event {
                cancel.lock().unwrap().take().unwrap().send(()).unwrap();
            }
        })
        .await;

        assert_eq!(result.unwrap(), Outcome::Cancelled);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Download `name` holding `body` with these settings
    pub async fn download_with(name: &str, body: &[u8], options: &DownloadOptions) -> Result<Outcome> {
        let page = detail_page(&TWO_MIRRORS[..1]).into_bytes();
        let (url, _) = serve_routes(&[("/", page), ("/one", attachment(name, body))], None).await;
        let (_cancel, cancelled) = oneshot::channel();
        download_comic(&http_client().unwrap(), &url, "Saga #2 (2012)", options, cancelled, &|_| ()).await
    }

    #[tokio::test]
    async fn a_pack_is_kept_unless_all_of_its_comics_are_damaged() {
        let jpg = crate::cbz::tests::page(64, 64, image::ImageFormat::Jpeg);
        let good = zip_of(&[("1.jpg", &jpg)]);
        let cut = zip_of(&[("1.jpg", &jpg[..jpg.len() / 2])]);
        let junk = b"no archive".to_vec();
        for (books, note) in [
            ([&good, &good, &good], Some(None)),
            ([&good, &good, &cut], Some(Some("C.cbz is damaged"))),
            // Found while unpacking, and only then by its pages
            ([&cut, &good, &junk], Some(Some("C.cbz, A.cbz are damaged"))),
            ([&cut, &junk, &cut], None),
        ] {
            let dir = temp_dir();
            let mut options = into_dir(&dir);
            options.config.verify_archives = true;
            let pack = zip_of(&[("A.cbz", books[0]), ("B.cbz", books[1]), ("C.cbz", books[2])]);
            let outcome = download_with("P.zip", &pack, &options).await;
            match note {
                Some(note) => {
                    let mut task = DownloadTask::new(1, "P".into(), "u".into());
                    task.apply(DownloadEvent::Finished(outcome));
                    assert_eq!((task.status, task.error.as_deref()), (DownloadStatus::Completed, note));
                    let all = ["A", "B", "C"].iter().zip(books).map(|(n, book)| (format!("P/{n}.cbz"), book.clone()));
                    assert_eq!(files_in(&dir), all.collect::<Vec<_>>());
                }
                None => {
                    assert!(outcome.unwrap_err().to_string().contains("corrupt archive"));
                    assert_eq!(files_in(&dir), []);
                }
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn a_corrupt_archive_fails_before_it_can_be_synced() {
        use crate::cbz::tests::page;
        let jpg = page(64, 64, image::ImageFormat::Jpeg);
        for staged in [false, true] {
            let root = temp_dir();
            let mut options = into_dir(&root.join("out"));
            options.config.use_local_staging = staged;
            options.config.staging_dir = root.join("stage").to_str().unwrap().into();
            options.config.verify_archives = true;
            let cut = zip_of(&[("1.jpg", &jpg[..jpg.len() / 2])]);
            let pack = zip_of(&[("Bad.cbz", &cut)]);
            for (name, body) in [("x.cbz", &cut), ("p.zip", &pack), ("t.cbz", &b"PK not really".to_vec())] {
                let error = download_with(name, body, &options).await.unwrap_err().to_string();
                assert!(error.contains("corrupt archive"), "{name}: {error}");
            }
            assert_eq!(files_in(&root), []);
            let good = download_with("x.cbz", &zip_of(&[("1.jpg", &jpg)]), &options).await.unwrap();
            assert!(matches!(good, Outcome::Saved(_)), "{good:?}");
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn a_comic_that_cannot_be_read_here_is_kept() {
        let jpg = crate::cbz::tests::page(64, 64, image::ImageFormat::Jpeg);
        let (good, bzip2) = (zip_of(&[("1.jpg", &jpg)]), include_bytes!("../tests/fixtures/bzip2.cbz"));
        for staged in [false, true] {
            let root = temp_dir();
            let mut options = staged_in(&root, staged);
            options.config.verify_archives = true;
            // As a `.cbr` too, which is renamed after its contents
            for name in ["x.cbz", "y.cbr"] {
                let mut task = DownloadTask::new(1, "X".into(), "u".into());
                task.apply(DownloadEvent::Finished(download_with(name, bzip2, &options).await));
                let kept = root.join("out").join(name).with_extension("cbz");
                assert_eq!(std::fs::read(&kept).unwrap(), bzip2);
                let error = task.error.unwrap();
                assert!(error.starts_with(&format!("Kept {}: ", kept.display())), "{error}");
                assert!(error.ends_with("1.png: compression method not supported: 12"), "{error}");
                assert_eq!(task.status, DownloadStatus::Failed);
            }
            assert_eq!(leftovers(&root), 2);

            // In a pack, it is only said
            let pack = zip_of(&[("One.cbz", &good), ("Two.cbz", bzip2)]);
            let saved = saved(download_with("P.zip", &pack, &options).await);
            assert!(saved.note.unwrap().starts_with("cannot check Two.cbz: "));
            assert_eq!(std::fs::read(root.join("out/P/Two.cbz")).unwrap(), bzip2);
            assert_eq!(leftovers(&root), 3);

            // Nor is a pack corrupt that is compressed so itself
            let pack = include_bytes!("../tests/fixtures/bzip2.zip");
            let error = download_with("Q.zip", pack, &options).await.unwrap_err();
            assert!(format!("{error:#}").contains("Cannot unpack: compression method not supported"), "{error:#}");
            assert_eq!(std::fs::read(root.join("out/Q.zip")).unwrap(), pack);
            assert_eq!(leftovers(&root), 4);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    /// Download a comic called `name` with `first` on the first mirror and
    /// `second` on the other. Also returns how many requests were made.
    async fn from_two_mirrors(name: &str, first: &[u8], second: &[u8], options: &DownloadOptions) -> (Result<Outcome>, usize) {
        let page = detail_page(&TWO_MIRRORS).into_bytes();
        let routes = [("/", page), ("/one", attachment(name, first)), ("/two", attachment(name, second))];
        let (url, requests) = serve_routes(&routes, None).await;
        let (_cancel, cancelled) = oneshot::channel();
        let result = download_comic(&http_client().unwrap(), &url, "T", options, cancelled, &|_| ()).await;
        let count = requests.lock().unwrap().len();
        (result, count)
    }

    fn verifying(dir: &Path) -> DownloadOptions {
        let mut options = into_dir(dir);
        options.config.verify_archives = true;
        options
    }

    fn saved(result: Result<Outcome>) -> Saved {
        match result.unwrap() {
            Outcome::Saved(saved) => saved,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_misnamed_rar_or_7z_gets_its_extension_on_the_first_mirror() {
        use crate::container::tests::{rar4_of, rar5_of, seven_zip_of};
        for (body, extension, convert) in [
            (rar5_of(b"pages"), "cbr", false),
            (rar4_of(b"pages"), "cbr", false),
            (seven_zip_of(b"pages"), "cb7", false),
            // Named first, so that conversion finds a .cbr
            (rar5_of(b"pages"), "cbr", true),
        ] {
            let dir = temp_dir();
            let mut options = verifying(&dir);
            options.config.convert_cbr = convert;
            let (result, requests) = from_two_mirrors("x.cbz", &body, b"unused", &options).await;
            let saved = saved(result);
            assert_eq!(requests, 2, "{extension}: the second mirror was asked");
            assert_eq!(saved.paths, [dir.join(format!("x/x.{extension}"))]);
            let note = saved.note.unwrap();
            let expected = if convert { "kept .cbr: no unrar" } else { &format!("saved as .{extension}: it is a ") };
            assert!(note.starts_with(expected), "{note}");
            assert_eq!(files_in(&dir), [(format!("x/x.{extension}"), body)]);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn a_zip_named_cbr_is_checked_and_stripped_as_a_cbz() {
        use crate::cbz::tests::page;
        let jpg = page(64, 64, image::ImageFormat::Jpeg);
        let good = zip_of(&[("1.jpg", &jpg), ("Thumbs.db", b"x")]);
        let cut = zip_of(&[("1.jpg", &jpg[..jpg.len() / 2])]);
        let dir = temp_dir();
        let mut options = verifying(&dir);
        options.config.strip_junk_files = true;
        let (result, requests) = from_two_mirrors("x.cbr", &cut, &good, &options).await;
        let saved = saved(result);
        assert_eq!((requests, saved.note), (3, None));
        assert_eq!(saved.paths, [dir.join("x/x.cbz")]);
        let [(name, content)] = &files_in(&dir)[..] else { panic!("{:?}", files_in(&dir)) };
        assert_eq!(name, "x/x.cbz");
        assert!(!content.windows(9).any(|w| w == b"Thumbs.db"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_cut_off_or_unknown_comic_falls_back_to_the_next_mirror() {
        use crate::container::tests::{rar4_of, rar5_of, seven_zip_of};
        let good = rar5_of(b"pages");
        let short = |whole: Vec<u8>| whole[..whole.len() - 10].to_vec();
        for bad in [
            short(rar5_of(b"other")),
            short(rar4_of(b"other")),
            short(seven_zip_of(b"other")),
            b"<!DOCTYPE html><p>busy".to_vec(),
            // An error page that does not start as one
            b"Just a moment...".to_vec(),
        ] {
            // No later check would look at a .cbr
            for name in ["x.cbz", "x.cbr"] {
                let dir = temp_dir();
                let (result, requests) = from_two_mirrors(name, &bad, &good, &verifying(&dir)).await;
                saved(result);
                assert_eq!(requests, 3, "{bad:?}");
                assert_eq!(files_in(&dir), [("x/x.cbr".to_string(), good.clone())], "{bad:?}");
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn without_verification_a_comic_is_still_named_by_its_contents() {
        use crate::container::tests::rar5_of;
        let whole = rar5_of(b"pages");
        for (body, expected) in [(&whole[..whole.len() - 10], "x/x.cbr"), (&b"who knows"[..], "x/x.cbz")] {
            let dir = temp_dir();
            let (result, requests) = from_two_mirrors("x.cbz", body, b"unused", &into_dir(&dir)).await;
            saved(result);
            assert_eq!(requests, 2);
            assert_eq!(files_in(&dir), [(expected.to_string(), body.to_vec())]);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn a_renamed_comic_never_overwrites() {
        use crate::container::tests::rar5_of;
        let dir = temp_dir();
        let options = verifying(&dir);
        for (content, expected) in [(b"first", "x/x.cbr"), (b"first", "x/x.cbr"), (b"other", "x/x (2).cbr")] {
            let (result, _) = from_two_mirrors("x.cbz", &rar5_of(content), b"unused", &options).await;
            assert_eq!(saved(result).paths, [dir.join(expected)]);
        }
        assert_eq!(files_in(&dir), [("x/x (2).cbr".to_string(), rar5_of(b"other")), ("x/x.cbr".to_string(), rar5_of(b"first"))]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_comics_of_a_pack_are_named_by_their_contents() {
        use crate::cbz::tests::page;
        use crate::container::tests::rar5_of;
        let zipped = zip_of(&[("1.jpg", &page(64, 64, image::ImageFormat::Jpeg))]);
        let rar = rar5_of(b"pages");
        // Each of the two "B" takes the other's extension
        let good = zip_of(&[("A.cbz", &rar), ("B.cbr", &zipped), ("B.cbz", &rar)]);
        let bad = zip_of(&[("C.cbz", &rar[..rar.len() - 10])]);
        let dir = temp_dir();
        let (result, requests) = from_two_mirrors("p.zip", &bad, &good, &verifying(&dir)).await;
        let saved = saved(result);
        assert_eq!(requests, 3);
        assert_eq!(saved.paths, [dir.join("p/A.cbr"), dir.join("p/B (2).cbz"), dir.join("p/B.cbr")]);
        assert_eq!(saved.note.as_deref(), Some("saved as .cbr: it is a RAR"));
        let expected = [("p/A.cbr", &rar), ("p/B (2).cbz", &zipped), ("p/B.cbr", &rar)];
        assert_eq!(files_in(&dir), expected.map(|(name, content)| (name.to_string(), content.clone())));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn staging_is_used_only_when_asked() {
        for staged in [false, true] {
            let root = temp_dir();
            let (out, stage) = (root.join("out"), root.join("stage"));
            let mut options = into_dir(&out);
            options.config.use_local_staging = staged;
            options.config.staging_dir = stage.to_str().unwrap().into();
            let zip = zip_of(&[("One.cbz", b"1")]);
            // What the output folder already holds stays
            std::fs::create_dir_all(out.join("p")).unwrap();
            std::fs::write(out.join("p/old.cbz"), "0").unwrap();

            let Outcome::Saved(saved) = download_with("p.zip", &zip, &options).await.unwrap() else { panic!("not saved") };
            assert_eq!((saved.folder, saved.files), (out.join("p"), Some(1)));
            let names: Vec<String> = files_in(&out).into_iter().map(|(name, _)| name).collect();
            assert_eq!(names, ["p/One.cbz", "p/old.cbz"]);
            assert_eq!(stage.exists(), staged);
            if staged {
                assert_eq!(std::fs::read_dir(&stage).unwrap().count(), 0);
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn download_follows_naming_settings() {
        let dir = temp_dir();
        let mut options = into_dir(&dir);
        options.config.use_local_staging = true;
        options.config.staging_dir = dir.join("stage").to_str().unwrap().into();
        options.config.group_by_series = true;
        download_with("Saga 002 (Digital) (x-Empire).cbz", b"PK1", &options).await.unwrap();
        options.config.group_by_series = false;
        options.config.clean_filenames = false;
        download_with("Saga 003 (Digital).cbz", b"PK2", &options).await.unwrap();
        options.config.auto_unzip = false;
        download_with("Pack.zip", &zip_of(&[("One.cbz", b"1")]), &options).await.unwrap();
        let names: Vec<String> = files_in(&dir).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["Pack/Pack.zip", "Saga 003 (Digital)/Saga 003 (Digital).cbz", "Saga/Saga 002.cbz"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_preview_says_where_a_download_goes() {
        let cbr = "Saga 001 (2012) (Digital) (x-Empire).cbr";
        let zip = "Saga 002 (2012) (Digital) (x-Empire).zip";
        for flags in 0..16 {
            let on = |bit: u32| flags & (1 << bit) != 0;
            let dir = temp_dir();
            let mut options = into_dir(&dir);
            let config = &mut options.config;
            (config.clean_filenames, config.auto_unzip, config.group_by_series) = (on(0), on(1), on(2));
            // Without a program for it, a .cbr stays one
            (config.convert_cbr, config.verify_archives) = (on(3), false);
            let mut expected = Vec::new();
            for (name, body) in [(cbr, b"Rar!\x1a\x07\x01\x00".to_vec()), (zip, zip_of(&[("1.jpg", b"1"), ("2.jpg", b"2")]))] {
                download_with(name, &body, &options).await.unwrap();
                // The title that `download_with` gives
                let path = preview(&options.config, None, None, "Saga #2 (2012)", name);
                // As `files_in` writes them, also on Windows
                expected.push(path.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/"));
            }
            let mut names: Vec<String> = files_in(&dir).into_iter().map(|(name, _)| name).collect();
            names.sort();
            expected.sort();
            assert_eq!(names, expected, "{flags:04b}");
            std::fs::remove_dir_all(dir).unwrap();
        }
        let config = AppConfig { output_dir: "/c".into(), convert_cbr: true, ..AppConfig::default() };
        let of = |config: &AppConfig, found| preview(config, Some(Extractor::Unrar), found, "Saga #1", cbr);
        assert_eq!(of(&config, Some(("Saga", 2012))), config.output_path().join("Saga (2012)/Saga 001 (2012).cbz"));
        // As in `DownloadOptions::new`
        let off = AppConfig { organize_series_folders: false, ..config.clone() };
        assert_eq!(of(&off, Some(("Saga", 2012))), of(&config, None));
    }

    #[tokio::test]
    async fn unplaceable_download_leaves_staging() {
        let dir = temp_dir();
        let mut options = into_dir(&dir);
        options.config.use_local_staging = true;
        options.config.staging_dir = dir.join("stage").to_str().unwrap().into();
        // A file where the comic's folder belongs
        std::fs::write(dir.join("x"), "").unwrap();
        let error = download_with("x.cbz", b"PK1", &options).await.unwrap_err();
        assert!(format!("{error:#}").contains("Kept "), "{error:#}");
        let kept = files_in(&dir);
        assert!(kept.iter().any(|(_, content)| content == b"PK1"), "{kept:?} {error:#}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_kept_comic_outlives_its_download() {
        for staged in [false, true] {
            let root = temp_dir();
            let options = staged_in(&root, staged);
            // A file where the comic's folder belongs
            std::fs::create_dir_all(root.join("out")).unwrap();
            std::fs::write(root.join("out/x"), "").unwrap();
            let page = detail_page(&TWO_MIRRORS[..1]).into_bytes();
            let (url, _) = serve_routes(&[("/", page), ("/one", attachment("x.cbz", b"PK1"))], None).await;
            let task = DownloadTask::queued(1, "Saga".into(), url.clone(), options.clone());
            let task = Mutex::new(task);
            let (_cancel, cancelled) = oneshot::channel();
            let report = |event| {
                task.lock().unwrap().apply(event);
            };
            let result = download_comic(&http_client().unwrap(), &url, "Saga", &options, cancelled, &report).await;
            report(DownloadEvent::Finished(result));
            let mut task = task.into_inner().unwrap();
            assert_eq!((&task.status, &task.options.resume), (&DownloadStatus::Failed, &None));

            // As Dismiss, and then the next start
            task.discard_partial();
            sweep(&options.config, &[]);
            let files = files_in(&root);
            let (kept, _) = files.iter().find(|(_, content)| content == b"PK1").expect("the comic is gone");
            assert!(kept.contains("/kept-") && kept.ends_with("/x/x.cbz"), "{kept}");
            let folder = root.join(kept);
            let folder = folder.parent().unwrap().to_str().unwrap();
            let slashes = |path: &str| path.replace('\\', "/");
            assert!(slashes(task.error.as_ref().unwrap()).contains(&slashes(folder)), "{:?} {folder}", task.error);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_sweep_removes_only_what_nobody_needs() {
        for staged in [false, true] {
            let root = temp_dir();
            let config = staged_in(&root, staged).config;
            let dir = root.join(if staged { "stage" } else { "out" });
            let make = |name: &str, file: &str| {
                std::fs::create_dir_all(dir.join(name)).unwrap();
                std::fs::write(dir.join(name).join(file), "x").unwrap();
                dir.join(name).join(file)
            };
            let entry = |part: PathBuf| Entry { part: Some(part), ..Entry::default() };
            make("baxter-1-0", "orphan.part");
            // Killed while unpacking: the history still names the partial file, which is a zip by now
            let unpacking = make("baxter-1-1", "pack.zip").with_extension("part");
            let referenced = make("baxter-1-2", "saga.part");
            make("baxter-1-3", "saga.cbz");
            let old = Entry { error: Some("Kept /old/baxter-1-3/Saga: full".into()), ..Entry::default() };
            make("kept-1-4", "saga.cbz");
            for name in ["baxter-comics", "baxter-1", "baxter-2099-x", "Saga"] {
                make(name, "saga.cbz");
            }
            std::fs::write(dir.join("baxter-9-9"), "a file").unwrap();
            // One that works, and one that kept its partial file for a retry
            let (working, lock) = Staging::create(&dir).unwrap();
            assert!(lock.is_some());
            let (waiting, held) = Staging::create(&dir).unwrap();
            let part = waiting.join("saga.part");
            std::fs::write(&part, "x").unwrap();
            drop(Staging { path: waiting.clone(), keep: true, part, keep_partial: Arc::default(), lock: held });

            sweep(&config, &[entry(unpacking), entry(referenced), old]);
            let mut left: Vec<String> =
                std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            left.sort();
            let name = |path: &Path| path.file_name().unwrap().to_str().unwrap().to_string();
            let mut expected: Vec<String> =
                ["Saga", "baxter-1", "baxter-1-2", "baxter-1-3", "baxter-2099-x", "baxter-9-9", "baxter-comics", "kept-1-4"]
                    .map(String::from)
                    .into();
            expected.extend([name(&working), name(&waiting)]);
            expected.sort();
            assert_eq!(left, expected);

            // Unlocked for a moment, as while a comic is kept
            drop(lock);
            sweep(&config, &[]);
            assert!(working.exists() && waiting.exists());
            // Its process has ended
            let ended = dir.join("baxter-1-7");
            std::fs::rename(&working, &ended).unwrap();
            sweep(&config, &[]);
            assert!(!ended.exists() && waiting.exists());
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    thread_local! {
        /// How long a file may get on the disk of this thread, before that is full
        pub static DISK: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
    }

    /// Fails if a file of `length` does not fit on the disk
    pub fn disk_takes(length: u64) -> std::io::Result<()> {
        if length > DISK.get() { Err(std::io::ErrorKind::StorageFull.into()) } else { Ok(()) }
    }

    #[tokio::test]
    async fn a_resumable_download_goes_on_once_the_disk_has_space_again() {
        let body: Vec<u8> = b"PK".iter().copied().chain((0..2_000_000u32).map(|n| (n % 251) as u8)).collect();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let starts = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn({
            let (body, starts, page) = (body.clone(), starts.clone(), detail_page(&[("Download now", &format!("{base}/dls/x"))]));
            async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut request = [0; 2048];
                    let n = socket.read(&mut request).await.unwrap();
                    let request = String::from_utf8_lossy(&request[..n]).into_owned();
                    if !request.starts_with("GET /dls/x ") {
                        let _ = socket.write_all(page.as_bytes()).await;
                        continue;
                    }
                    let from = request.split_once("range: bytes=").and_then(|(_, r)| r.split_once('-')?.0.parse::<usize>().ok());
                    starts.lock().unwrap().push(from);
                    let (from, size) = (from.unwrap_or(0), body.len());
                    let status = if from > 0 { "206 Partial Content" } else { "200 OK" };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Range: bytes {from}-{}/{size}\r\nContent-Length: {}\r\n\r\n",
                        size - 1,
                        size - from
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body[from..]).await;
                }
            }
        });
        let run = async |options: DownloadOptions, disk: u64| {
            DISK.set(disk);
            let task = Mutex::new(DownloadTask::queued(1, "T".into(), base.clone(), options.clone()));
            let (_cancel, cancelled) = oneshot::channel();
            let report = |event| {
                task.lock().unwrap().apply(event);
            };
            let result = download_comic(&http_client().unwrap(), &base, "T", &options, cancelled, &report).await;
            report(DownloadEvent::Finished(result));
            DISK.set(u64::MAX);
            task.into_inner().unwrap()
        };
        for staged in [false, true] {
            let root = temp_dir();
            let options = DownloadOptions { resumable: true, ..staged_in(&root, staged) };
            starts.lock().unwrap().clear();
            let mut task = DownloadTask::new(1, String::new(), String::new());
            let mut sizes = vec![0];
            // Still too full at the second try, which must not lose what the first one got
            for disk in [500_000, 500_000, 1_500_000] {
                let options = if sizes.len() == 1 { options.clone() } else { task.options };
                task = run(options, disk).await;
                assert_eq!(task.status, DownloadStatus::Failed);
                assert!(task.error.as_ref().unwrap().contains("space"), "{:?}", task.error);
                let part = std::fs::read(&task.options.resume.as_ref().unwrap().part).unwrap();
                assert!(part.len() as u64 <= disk && part == body[..part.len()]);
                assert!(part.len() >= *sizes.last().unwrap() && !part.is_empty());
                sizes.push(part.len());
            }
            task = run(task.options, u64::MAX).await;
            assert_eq!((task.status, task.saved.unwrap().size), (DownloadStatus::Completed, body.len() as u64));
            assert_eq!(files_in(&root), [("out/T/T.cbz".to_string(), body.clone())]);
            let expected: Vec<_> = sizes.iter().map(|size| Some(*size).filter(|size| *size > 0)).collect();
            assert_eq!(*starts.lock().unwrap(), expected);
            std::fs::remove_dir_all(root).unwrap();

            // Without another try, nothing is left. Nor is it if nothing got onto the disk.
            for (resumable, disk) in [(false, 500_000), (true, 0)] {
                let root = temp_dir();
                let task = run(DownloadOptions { resumable, ..staged_in(&root, staged) }, disk).await;
                assert_eq!((task.status, task.options.resume), (DownloadStatus::Failed, None));
                assert_eq!(leftovers(&root), 0, "{resumable} {disk}");
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn a_resumable_download_keeps_its_partial_file_if_the_network_failed() {
        const MISSING: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
        for staged in [false, true] {
            // An empty answer is a closed connection
            for (last, resumable, kept) in
                [(DROPPED, true, 1), ("", true, 1), (MISSING, true, 1), (MISSING, false, 0), ("", false, 0)]
            {
                let root = temp_dir();
                let options = DownloadOptions { resumable, ..staged_in(&root, staged) };
                assert!(from_mirrors(&[DROPPED, last], &options).await.0.is_err());
                let parts = files_in(&root);
                assert_eq!((parts.len(), leftovers(&root)), (kept, kept), "{last} {resumable}");
                assert!(parts.iter().all(|(name, content)| name.ends_with(".part") && content == b"PK-"));
                std::fs::remove_dir_all(root).unwrap();
            }
        }
        // Only the mirror it came from decides, here in an earlier session
        for (own, other, kept) in [("", MISSING, true), (MISSING, "", false), (MISSING, MISSING, false)] {
            let root = temp_dir();
            let mut options = DownloadOptions { resumable: true, ..staged_in(&root, true) };
            let part = root.join("stage/baxter-1-0/T.part");
            std::fs::create_dir_all(part.parent().unwrap()).unwrap();
            std::fs::write(&part, "PK-").unwrap();
            let (base, _) = serve_routes(&[("/own", own), ("/other", other)], None).await;
            options.resume = Some(Resume { part: part.clone(), url: format!("{base}/own"), total: 7 });
            let mirrors = ["other", "own"].map(|name| DownloadMirror {
                label: name.into(),
                url: format!("{base}/{name}"),
                source_type: SourceType::Direct,
            });
            let (_cancel, cancelled) = oneshot::channel();
            let client = http_client().unwrap();
            assert!(download_from_mirrors(&client, &mirrors, "T", &options, cancelled, &|_| ()).await.is_err());
            assert_eq!(part.is_file(), kept, "{own} {other}");
            std::fs::remove_dir_all(root).unwrap();
        }
        // Also if there are links for a browser, and then a retry goes on with it
        let root = temp_dir();
        let options = DownloadOptions { resumable: true, ..staged_in(&root, true) };
        let page = detail_page(&[TWO_MIRRORS[0], ("Mediafire", "https://www.mediafire.com/file/abc")]);
        let run = async |options: DownloadOptions, answer: &str| {
            let (url, requests) = serve_routes(&[("/", page.as_str()), ("/one", answer)], None).await;
            let task = Mutex::new(DownloadTask::queued(1, "T".into(), url.clone(), options.clone()));
            let (_cancel, cancelled) = oneshot::channel();
            let report = |event| {
                task.lock().unwrap().apply(event);
            };
            let result = download_comic(&http_client().unwrap(), &url, "T", &options, cancelled, &report).await;
            report(DownloadEvent::Finished(result));
            let last = requests.lock().unwrap().last().unwrap().clone();
            (task.into_inner().unwrap(), last)
        };
        let (task, _) = run(options, DROPPED).await;
        assert_eq!(task.status, DownloadStatus::LinksSaved);
        assert!(task.options.resume.as_ref().unwrap().part.is_file());
        let rest = response("206 Partial Content", "Content-Range: bytes 3-6/7\r\n", "rest");
        let (task, request) = run(task.options, &rest).await;
        assert!(request.contains("range: bytes=3-"), "{request}");
        assert_eq!((task.status, task.saved.unwrap().size), (DownloadStatus::Completed, 7));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failure_after_cancelling_leaves_no_partial_file() {
        let root = temp_dir();
        let options = staged_in(&root, true);
        let (dir, _lock) = Staging::create(&options.config.staging_root()).unwrap();
        let part = dir.join("x.part");
        std::fs::write(&part, "x").unwrap();
        let mut task = DownloadTask::queued(1, "T".into(), String::new(), options);
        task.options.resume = Some(Resume { part, url: String::new(), total: 0 });
        task.status = DownloadStatus::Cancelled;
        task.apply(DownloadEvent::Finished(Err(anyhow::anyhow!("offline"))));
        assert_eq!((task.status, dir.exists()), (DownloadStatus::Cancelled, false));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn series_folders_group_issues_by_start_year() {
        let (vine, _) = comicvine::tests::mock("200 OK").await;
        let lookup = Lookup { vine, hint: None };
        let folder = async |lookup: &Lookup, title: &str| lookup.series(title).await.map(|found| found.map(|(folder, _)| folder));
        for title in ["Saga #3 (2012)", "Saga #60 (2022)"] {
            assert_eq!(folder(&lookup, title).await.unwrap().as_deref(), Some("Saga (2012)"), "{title}");
        }
        // No match, or a week of many series
        assert_eq!(folder(&lookup, "Zzz #1 (2020)").await.unwrap(), None);
        assert_eq!(folder(&lookup, "Saga Weekly Pack").await.unwrap(), None);
        let (vine, _) = comicvine::tests::mock("500 Oops").await;
        assert!(folder(&Lookup { vine, ..lookup }, "Saga #3").await.is_err());

        // Without a start year, the issue's cover year
        let (vine, _) = comicvine::tests::mock_search("200 OK", r#"[{"id":1,"name":"Saga"}]"#.into()).await;
        assert_eq!(folder(&Lookup { vine, hint: None }, "Saga #3 (2015)").await.unwrap().as_deref(), Some("Saga (2012)"));
    }

    #[tokio::test]
    async fn downloads_into_the_series_folder() {
        for (staged, status, expected) in
            [(false, "200 OK", "Saga (2012)/x.cbz"), (true, "200 OK", "Saga (2012)/x.cbz"), (true, "500 Oops", "x/x.cbz")]
        {
            let root = temp_dir();
            let out = root.join("out");
            let mut options = into_dir(&out);
            options.config.use_local_staging = staged;
            options.config.staging_dir = root.join("stage").to_str().unwrap().into();
            let (vine, _) = comicvine::tests::mock(status).await;
            options.series = Some(Lookup { vine, hint: None });
            let outcome = download_with("x.cbz", b"PK1", &options).await.unwrap();
            assert_eq!(files_in(&out), [(expected.to_string(), b"PK1".to_vec())]);
            // It is said why it is in another folder
            let Outcome::Saved(Saved { note, .. }) = outcome else { panic!("{outcome:?}") };
            assert_eq!(note.is_some_and(|note| note.starts_with("no series folder: ")), status != "200 OK");
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn downloads_into_one_folder_at_once_do_not_collide() {
        for staged in [false, true] {
            let root = temp_dir();
            let out = root.join("out");
            let mut options = into_dir(&out);
            options.config.use_local_staging = staged;
            options.config.staging_dir = root.join("stage").to_str().unwrap().into();
            options.folder = Some("Saga (2012)".into());
            // Zips of one name, so partial, zip and unpack directory would all clash
            let (one, open_one) = gated_server("p.zip", &zip_of(&[("One.cbz", b"1")])).await;
            let (two, open_two) = gated_server("p.zip", &zip_of(&[("Two.cbz", b"2")])).await;
            let client = http_client().unwrap();
            let download = |url: String| {
                let (client, options) = (client.clone(), options.clone());
                async move {
                    let (_cancel, cancelled) = oneshot::channel();
                    download_comic(&client, &url, "T", &options, cancelled, &|_| ()).await
                }
            };
            let both_underway = async {
                wait_for_parts(&root, 2).await;
                open_one.send(true).unwrap();
                open_two.send(true).unwrap();
            };
            let (one, two, ()) = tokio::join!(download(one), download(two), both_underway);
            for result in [one, two] {
                assert!(matches!(result.unwrap(), Outcome::Saved(Saved { files: Some(1), .. })));
            }
            // Nothing is left over either
            assert_eq!(
                files_in(&root),
                [("out/Saga (2012)/One.cbz".to_string(), b"1".to_vec()), ("out/Saga (2012)/Two.cbz".to_string(), b"2".to_vec())]
            );
            assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn an_empty_folder_is_the_output_directory() {
        for staged in [false, true] {
            let root = temp_dir();
            let out = root.join("out");
            let mut options = into_dir(&out);
            options.config.use_local_staging = staged;
            options.config.staging_dir = root.join("stage").to_str().unwrap().into();
            options.folder = Some(String::new());
            download_with("a.cbz", b"PK1", &options).await.unwrap();
            download_with("p.zip", &zip_of(&[("b.cbz", b"2")]), &options).await.unwrap();
            let names: Vec<String> = files_in(&out).into_iter().map(|(name, _)| name).collect();
            assert_eq!(names, ["a.cbz", "b.cbz"]);
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}
