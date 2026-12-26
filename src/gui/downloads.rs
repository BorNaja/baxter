//! The Downloads view, and the queue behind it: which downloads and syncs run,
//! and what of them outlives the session.

use super::state::{Action, App, Message};
use super::theme;
use crate::config;
use crate::download::{self, DownloadEvent, DownloadOptions, DownloadStatus, DownloadTask, Outcome, format_bytes};
use crate::rsync::{self, SyncState};
use futures_util::{Stream, StreamExt, stream};
use iced::futures::channel::mpsc;
use iced::widget::{button, center, column, container, progress_bar, row, scrollable, text};
use iced::{Center, Color, Element, Fill, Task};
use reqwest::Client;
use std::future::ready;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::oneshot;

/// How long closing waits for the downloads to stop
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// How many ended downloads are listed
const RECENT: usize = 50;

/// A download that runs
pub struct Active {
    id: u64,
    /// Dropping it cancels the download, which may take a moment to stop
    pub(super) cancel: Option<oneshot::Sender<()>>,
}

impl DownloadTask {
    pub(super) fn is_choosing(&self) -> bool {
        self.status == DownloadStatus::Choosing
    }

    fn is_unfinished(&self) -> bool {
        use DownloadStatus::{Choosing, Downloading, Extracting, Pending};
        matches!(self.status, Pending | Choosing | Downloading | Extracting)
    }

    fn can_sync(&self) -> bool {
        self.status == DownloadStatus::Completed && matches!(self.sync, SyncState::None | SyncState::Failed(_))
    }
}

/// Run a download, and report until it finished, one way or another
pub(super) fn events(
    client: Client,
    url: String,
    title: String,
    options: DownloadOptions,
    cancelled: oneshot::Receiver<()>,
) -> impl Stream<Item = DownloadEvent> {
    let (sender, receiver) = mpsc::unbounded();
    let work = async move {
        let report = |event| {
            // Fails only when the app is quitting
            let _ = sender.unbounded_send(event);
        };
        let result = download::download_comic(&client, &url, &title, &options, cancelled, &report).await;
        report(DownloadEvent::Finished(result));
    };
    // On its own, so that a panic is reported like any other failure
    let crash = stream::once(async move { tokio::spawn(work).await })
        .filter_map(|end| ready(end.err().map(|e| DownloadEvent::Finished(Err(anyhow::anyhow!("The download crashed: {e}"))))));
    stream::select(receiver, crash)
}

impl App {
    /// Bring back the downloads of earlier sessions
    pub fn recover_downloads(&mut self) {
        let mut tasks = Vec::new();
        for entry in self.history.entries.iter().filter(|e| !e.cleared_from_ui) {
            let mut task = entry.task();
            let mut options = self.options_for(&task.url, entry.destination.clone(), entry.subfolder.clone());
            options.book.clone_from(&entry.book);
            for lookup in [&mut options.tag, &mut options.series].into_iter().flatten() {
                lookup.picked = task.meta.choice();
            }
            if task.status == DownloadStatus::Pending {
                options.resume = entry.resume();
                task.bytes_downloaded = options.resume.as_ref().and_then(|r| r.part.metadata().ok()).map_or(0, |m| m.len());
                task.error = None;
            }
            task.options = options;
            // What a sync was doing when the app quit is not known
            if matches!(task.sync, SyncState::Queued | SyncState::Syncing) {
                let there = entry.files.iter().any(|f| f.exists());
                task.sync = match (there, self.syncs_itself()) {
                    (false, _) => SyncState::Failed("The local files are gone".into()),
                    (true, true) => SyncState::Queued,
                    (true, false) => SyncState::Failed("Interrupted".into()),
                };
            }
            tasks.push(task);
        }
        self.downloads = tasks;
        self.record();
    }

    fn can_rsync(&self) -> bool {
        !self.config.rsync_destination.trim().is_empty()
    }

    fn syncs_itself(&self) -> bool {
        self.config.rsync_auto_sync && self.can_rsync()
    }

    pub fn unfinished(&self) -> usize {
        self.downloads.iter().filter(|t| t.is_unfinished()).count()
    }

    /// Start waiting downloads while fewer run than the settings allow
    pub fn start_downloads(&mut self) -> Task<Message> {
        let mut started = Vec::new();
        while self.active.len() < self.config.concurrent_downloads() {
            let Some(task) = self.downloads.iter_mut().find(|t| t.status == DownloadStatus::Pending) else { break };
            task.status = DownloadStatus::Downloading;
            let id = task.id;
            let (cancel, cancelled) = oneshot::channel();
            let events = events(self.client.clone(), task.url.clone(), task.title.clone(), task.options.clone(), cancelled);
            self.active.push(Active { id, cancel: Some(cancel) });
            started.push(Task::stream(events.map(move |event| Message::Download { id, event })));
        }
        if !started.is_empty() {
            self.record();
        }
        Task::batch(started)
    }

    pub fn download_event(&mut self, id: u64, event: DownloadEvent) -> Task<Message> {
        if matches!(event, DownloadEvent::Finished(_)) {
            self.active.retain(|a| a.id != id);
        }
        let auto_sync = self.syncs_itself();
        let Some(task) = self.downloads.iter_mut().find(|t| t.id == id) else { return self.start_downloads() };
        let progress = matches!(event, DownloadEvent::Progress { .. });
        if task.apply(event) == Some(true) && auto_sync {
            task.sync = SyncState::Queued;
        }
        if progress {
            return Task::none();
        }
        self.record();
        Task::batch([self.start_downloads(), self.start_sync()])
    }

    pub fn cancel(&mut self, id: u64) {
        let Some(task) = self.downloads.iter_mut().find(|t| t.id == id && t.is_unfinished()) else { return };
        task.status = DownloadStatus::Cancelled;
        match self.active.iter_mut().find(|a| a.id == id) {
            // It removes its partial file itself
            Some(active) => active.cancel = None,
            None => {
                task.error = None;
                task.discard_partial();
            }
        }
        self.record();
    }

    /// Queue all finished downloads that are neither synced nor on their way
    pub fn queue_syncs(&mut self) {
        if !self.can_rsync() {
            return;
        }
        for task in self.downloads.iter_mut().filter(|t| t.can_sync()) {
            task.sync = SyncState::Queued;
        }
        self.record();
    }

    /// Start the next queued rsync if none is running
    pub fn start_sync(&mut self) -> Task<Message> {
        if self.syncing.is_some() {
            return Task::none();
        }
        let Some(task) = self.downloads.iter_mut().find(|t| t.sync == SyncState::Queued) else { return Task::none() };
        task.sync = SyncState::Syncing;
        let (id, own) = (task.id, task.options.config.output_path());
        let files = task.saved.as_ref().map(|s| s.paths.clone()).unwrap_or_default();
        let config = self.config.clone();
        let push = async move { Message::Synced { id, result: rsync::push(&config, own, &files).await } };
        let (push, handle) = Task::future(push).abortable();
        self.syncing = Some(handle);
        self.record();
        push
    }

    pub fn finish_sync(&mut self, id: u64, result: Result<(), String>) {
        self.syncing = None;
        if let Some(task) = self.downloads.iter_mut().find(|t| t.id == id) {
            task.sync = match result {
                Ok(()) => SyncState::Synced,
                Err(why) => SyncState::Failed(why),
            };
        }
        self.record();
    }

    /// Stop the downloads because the app quits: they leave their partial files,
    /// unless the user cancelled them before
    pub fn stop_downloads(&mut self) {
        for active in &mut self.active {
            let task = self.downloads.iter().find(|t| t.id == active.id);
            if let Some(task) = task.filter(|_| active.cancel.is_some()) {
                task.options.keep_partial.store(true, Ordering::Relaxed);
            }
            active.cancel = None;
        }
    }

    /// Like `download_event`, after `stop_downloads`
    pub fn last_download_event(&mut self, id: u64, event: DownloadEvent) {
        if matches!(event, DownloadEvent::Finished(_)) {
            self.active.retain(|a| a.id != id);
        }
        let auto_sync = self.syncs_itself();
        let Some(task) = self.downloads.iter_mut().find(|t| t.id == id) else { return };
        let stopped = matches!(event, DownloadEvent::Finished(Ok(Outcome::Cancelled)));
        // Stopped by quitting: it goes on from its partial file next time
        if !(stopped && task.status != DownloadStatus::Cancelled) && task.apply(event) == Some(true) && auto_sync {
            task.sync = SyncState::Queued;
        }
        self.record();
    }
}

pub fn view(app: &App) -> Element<'_, Action> {
    let (unfinished, ended): (Vec<_>, Vec<_>) = app.downloads.iter().rev().partition(|t| t.is_unfinished());
    let mut bar = row![text("Downloads").size(18).width(Fill)].spacing(12).align_y(Center);
    if !app.history.is_recorded() {
        bar = bar.push(text("Not recorded in the history").size(13).color(theme::DANGER));
    }
    if app.can_rsync() {
        let waiting = app.downloads.iter().filter(|t| t.can_sync()).count();
        let label = match (waiting, &app.syncing) {
            (0, Some(_)) => "Syncing...".to_string(),
            (0, None) => "All synced".to_string(),
            (n, _) => format!("Sync ({n})"),
        };
        let sync = (waiting > 0).then_some(Action::Sync);
        bar = bar.push(button(text(label).size(14)).padding([7, 16]).style(theme::primary).on_press_maybe(sync));
    }
    let bar = container(bar).padding([12, 20]);
    if app.downloads.is_empty() {
        return column![bar, center(text("No downloads yet").color(theme::MUTED))].into();
    }
    let hidden = ended.len().saturating_sub(RECENT);
    let mut list = column(unfinished.into_iter().chain(ended.into_iter().take(RECENT)).map(|t| entry(app, t))).spacing(10);
    if hidden > 0 {
        list = list.push(text(format!("{hidden} older downloads are not shown")).size(13).color(theme::MUTED));
    }
    column![bar, scrollable(container(list).padding([4, 20])).width(Fill).height(Fill)].into()
}

fn entry<'a>(app: &App, task: &'a DownloadTask) -> Element<'a, Action> {
    let color = match task.status {
        DownloadStatus::Completed => theme::SUCCESS,
        DownloadStatus::Failed => theme::DANGER,
        DownloadStatus::Downloading | DownloadStatus::Extracting | DownloadStatus::Choosing => theme::ACCENT,
        _ => theme::MUTED,
    };
    let small = |line: String, color: Color| text(line).size(13).color(color);
    let mut status = row![small(task.status.to_string(), color)].spacing(14);
    if let Some(mirror) = task.active_mirror() {
        status = status.push(small(mirror, theme::MUTED));
    }
    let running = matches!(task.status, DownloadStatus::Downloading | DownloadStatus::Extracting);
    let amount = match (task.bytes_downloaded, task.total_bytes) {
        (0, 0) => None,
        (done, total) if task.is_unfinished() && total > 0 => {
            Some(format!("{} of {} ({:.0}%)", format_bytes(done), format_bytes(total), task.progress_percent()))
        }
        (done, _) => Some(format_bytes(done)),
    };
    status = status.push(amount.map(|amount| small(amount, theme::MUTED)));
    let sync = match &task.sync {
        SyncState::None if app.can_rsync() && task.can_sync() => Some(("Not synced".to_string(), theme::MUTED)),
        SyncState::None => None,
        SyncState::Queued => Some(("Waiting to sync".to_string(), theme::MUTED)),
        SyncState::Syncing => Some(("Syncing...".to_string(), theme::ACCENT)),
        SyncState::Synced => Some(("Synced".to_string(), theme::SUCCESS)),
        SyncState::Failed(why) => Some((format!("Sync failed: {why}"), theme::DANGER)),
    };
    status = status.push(sync.map(|(line, color)| small(line, color)));

    let mut lines = column![text(&task.title).size(15), status].spacing(6).width(Fill);
    if running {
        lines = lines.push(progress_bar(0.0..=100.0, task.progress_percent() as f32).girth(8).style(theme::progress));
    }
    if let Some(error) = &task.error {
        let color = if task.status == DownloadStatus::Failed { theme::DANGER } else { theme::MUTED };
        lines = lines.push(small(error.clone(), color));
    }
    if let Some(saved) = &task.saved {
        lines = lines.push(small(config::short(&saved.folder), theme::MUTED));
    }

    let act = |label, action| button(text(label).size(13)).padding([5, 12]).style(theme::secondary).on_press(action);
    let mut entry = row![lines].spacing(12).align_y(Center);
    if task.is_choosing() {
        entry = entry.push(act("Choose books", Action::ChooseBooks(task.id)));
    }
    if task.is_unfinished() {
        entry = entry.push(act("Cancel", Action::Cancel(task.id)));
    }
    container(entry).padding(14).width(Fill).style(theme::panel).into()
}
