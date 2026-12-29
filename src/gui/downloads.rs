//! The Downloads view, and the queue behind it: which downloads and syncs run,
//! and what of them outlives the session.

use super::state::{Action, App, Message};
use super::theme;
use crate::config::{self, NotifyMode};
use crate::download::{self, DownloadEvent, DownloadOptions, DownloadStatus, DownloadTask, Outcome};
use crate::notify::{self, Notice};
use crate::peek;
use crate::process;
use crate::rsync::{self, SyncState};
use futures_util::{Stream, StreamExt, stream};
use iced::futures::channel::mpsc;
use iced::widget::{button, center, column, container, progress_bar, row, scrollable, text};
use iced::{Center, Element, Fill, Task};
use reqwest::Client;
use std::collections::HashSet;
use std::future::ready;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::spawn_blocking;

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

impl Active {
    pub(super) fn is(&self, id: u64) -> bool {
        self.id == id
    }
}

impl DownloadTask {
    pub(super) fn is_choosing(&self) -> bool {
        self.status == DownloadStatus::Choosing
    }

    fn is_unfinished(&self) -> bool {
        use DownloadStatus::{Choosing, Downloading, Extracting, Pending};
        matches!(self.status, Pending | Choosing | Downloading | Extracting)
    }

    pub(super) fn is_finished(&self) -> bool {
        self.status == DownloadStatus::Completed
    }

    fn can_retry(&self) -> bool {
        use DownloadStatus::{Cancelled, Failed, LinksSaved};
        matches!(self.status, Failed | Cancelled | LinksSaved)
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
    /// Bring back the downloads of earlier sessions. Without the user's settings, queued
    /// syncs just wait for a session that has them.
    pub fn recover_downloads(&mut self, has_settings: bool) {
        let mut tasks = Vec::new();
        for entry in self.history.entries.iter().filter(|e| !e.cleared_from_ui) {
            let mut task = entry.task();
            let mut options = self.options_for(&task.url, entry.destination.clone(), entry.subfolder.clone());
            options.book.clone_from(&entry.book);
            options.resume = entry.resume().and_then(|r| r.recover(&mut options.config));
            if task.status == DownloadStatus::Pending {
                task.bytes_downloaded = options.resume.as_ref().and_then(|r| r.part.metadata().ok()).map_or(0, |m| m.len());
                task.error = None;
            }
            task.options = options;
            // What a sync was doing when the app quit is not known
            if matches!(task.sync, SyncState::Queued | SyncState::Syncing) {
                let there = entry.files.iter().any(|f| f.exists());
                task.sync = match (there, self.syncs_itself() || !has_settings) {
                    (false, _) => SyncState::Failed("The local files are gone".into()),
                    (true, true) => SyncState::Queued,
                    (true, false) => SyncState::Failed("Interrupted".into()),
                };
            }
            tasks.push(task);
        }
        self.downloads = tasks;
        self.record(&[]);
    }

    pub(super) fn can_rsync(&self) -> bool {
        !self.config.rsync_destination.trim().is_empty()
    }

    pub(super) fn syncs_itself(&self) -> bool {
        self.config.rsync_auto_sync && self.can_rsync()
    }

    pub fn unfinished(&self) -> usize {
        self.downloads.iter().filter(|t| t.is_unfinished()).count()
    }

    /// The downloads that are not over yet of the page at `url`
    pub fn unfinished_of(&self, url: &str) -> impl Iterator<Item = &DownloadTask> {
        self.downloads.iter().filter(move |t| t.is_unfinished() && t.url == url)
    }

    /// The download that is not over yet of the page at `url`, or of only this `book` of it. One
    /// that runs goes before one that waits.
    pub fn in_progress(&self, url: &str, book: Option<&str>) -> Option<&DownloadTask> {
        let same = |t: &&DownloadTask| book.is_none() || t.options.book.as_deref() == book;
        self.unfinished_of(url).filter(same).max_by_key(|t| t.status != DownloadStatus::Pending)
    }

    pub fn open_page(&self, id: u64) -> Task<Message> {
        let Some(task) = self.downloads.iter().find(|t| t.id == id) else { return Task::none() };
        let url = task.url.clone();
        Task::future(async move { Message::Opened(process::open_page(&url).await) })
    }

    pub fn show_folder(&self, id: u64) -> Task<Message> {
        let saved = self.downloads.iter().find(|t| t.id == id).and_then(|t| t.saved.as_ref());
        let Some(folder) = saved.map(|s| s.folder.clone()) else { return Task::none() };
        Task::future(async move { Message::Opened(process::open_folder(folder).await) })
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
            self.record(&[]);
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
        let ended = task.apply(event);
        if progress {
            return Task::none();
        }
        if let Some(ok) = ended {
            let will_sync = ok && auto_sync;
            if will_sync {
                task.sync = SyncState::Queued;
            }
            self.batch.downloaded(id, ok, will_sync);
            if !will_sync {
                self.notify_download(id, ok, None);
            }
        }
        self.record(&[]);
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
        self.record(&[]);
    }

    /// Cancel all that is not over yet of the page at `url`, from its button in the results
    pub fn cancel_page(&mut self, url: &str) {
        if self.browse.is_just_uncovered() || self.browse.is_double_click(url) {
            return;
        }
        let ids: Vec<u64> = self.unfinished_of(url).map(|t| t.id).collect();
        for id in ids {
            self.cancel(id);
        }
    }

    /// Whether it has ended for good: one that was cancelled may still save its file, or
    /// leave a partial one to remove
    fn has_stopped(&self, task: &DownloadTask) -> bool {
        !task.is_unfinished() && !self.active.iter().any(|a| a.id == task.id)
    }

    fn can_clear(&self, task: &DownloadTask) -> bool {
        self.has_stopped(task) && !matches!(task.sync, SyncState::Queued | SyncState::Syncing)
    }

    /// Queue a download that failed or was cancelled again, with the settings as they are
    /// now, but for the staging directory if there is a partial file to go on with elsewhere.
    pub fn retry(&mut self, id: u64) -> Task<Message> {
        let Some(index) = self.downloads.iter().position(|t| t.id == id && t.can_retry() && self.has_stopped(t)) else {
            return Task::none();
        };
        let old = &self.downloads[index];
        if self.in_progress(&old.url, old.options.book.as_deref()).is_some() {
            self.error = Some(format!("Not tried again, as another download of it goes on: {}", old.title));
            return Task::none();
        }
        if let Some(Err(e)) = old.error.as_deref().map(download::keep_named) {
            self.error = Some(format!("Not tried again, as the comic of the last time cannot be kept: {e}"));
            return Task::none();
        }
        let mut options = self.options_for(&old.url, self.config.output_dir.clone(), old.options.folder.clone());
        options.book.clone_from(&old.options.book);
        options.resume = old.options.resume.clone().and_then(|r| r.recover(&mut options.config));
        let task = &mut self.downloads[index];
        if options.resume.is_none() {
            // It would be left where nothing looks for it
            task.discard_partial();
        }
        task.options = options;
        task.status = DownloadStatus::Pending;
        (task.error, task.links_file) = (None, None);
        task.mirrors.clear();
        if task.options.resume.is_none() {
            (task.bytes_downloaded, task.total_bytes) = (0, 0);
        }
        self.record(&[]);
        self.start_downloads()
    }

    /// Take the downloads that `which` picks off the list, unless something still
    /// happens to them. The history keeps them, but not their partial files.
    pub fn clear(&mut self, which: impl Fn(&DownloadTask) -> bool) {
        let cleared: Vec<u64> = self.downloads.iter().filter(|t| which(t) && self.can_clear(t)).map(|t| t.id).collect();
        if cleared.is_empty() {
            return;
        }
        for task in self.downloads.iter_mut().filter(|t| cleared.contains(&t.id)) {
            task.discard_partial();
        }
        // As they are now, before they leave the list
        self.record(&cleared);
        self.downloads.retain(|t| !cleared.contains(&t.id));
    }

    /// Those that go on, and the ended ones that are listed, each from the last on
    fn listed(&self) -> impl Iterator<Item = &DownloadTask> {
        let newest = || self.downloads.iter().rev();
        newest().filter(|t| t.is_unfinished()).chain(newest().filter(|t| !t.is_unfinished()).take(RECENT))
    }

    /// Look which downloads have pages, if that may have changed. Off this thread, as the drive
    /// may sleep, and one look at a time, so that they do not pile up if it never answers.
    pub fn find_peekable(&mut self) -> Task<Message> {
        if self.looking || !std::mem::take(&mut self.files_changed) {
            return Task::none();
        }
        let files: Vec<_> = self.listed().filter_map(|t| Some((t.id, peek::files(t).ok()?))).collect();
        self.looking = true;
        Task::future(async move {
            let look =
                move || files.into_iter().filter(|(_, files)| files.iter().any(|f| f.is_file())).map(|(id, _)| id).collect();
            Message::Peekable(spawn_blocking(look).await.unwrap_or_default())
        })
    }

    /// The list may have changed during the look, so only what is still finished counts. What
    /// else changed is then looked at anew.
    pub fn found_peekable(&mut self, found: HashSet<u64>) {
        self.looking = false;
        self.peekable = self.downloads.iter().filter(|t| t.is_finished() && found.contains(&t.id)).map(|t| t.id).collect();
    }

    fn notify_download(&mut self, id: u64, ok: bool, synced: Option<bool>) {
        if !self.config.notifications || self.config.notify_mode != NotifyMode::PerDownload {
            return;
        }
        if let Some(task) = self.downloads.iter().find(|t| t.id == id) {
            self.notices.push(notify::item(&task.title, ok, synced));
        }
    }

    /// What there is to tell. The downloads are summed up once none is running or
    /// waiting, and their automatic syncs have ended.
    pub fn take_notices(&mut self) -> Vec<Notice> {
        use DownloadStatus::{Downloading, Extracting, Pending};
        let busy = !self.active.is_empty()
            || self.batch.is_syncing()
            || self.downloads.iter().any(|t| matches!(t.status, Pending | Downloading | Extracting));
        if !busy {
            let summary = self.batch.take();
            if self.config.notifications && self.config.notify_mode == NotifyMode::QueueComplete {
                self.notices.extend(summary);
            }
        }
        std::mem::take(&mut self.notices)
    }

    /// Queue all finished downloads that are neither synced nor on their way
    pub fn queue_syncs(&mut self) {
        if !self.can_rsync() {
            return;
        }
        for task in self.downloads.iter_mut().filter(|t| t.can_sync()) {
            task.sync = SyncState::Queued;
        }
        self.record(&[]);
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
        self.record(&[]);
        push
    }

    pub fn finish_sync(&mut self, id: u64, result: Result<(), String>) {
        self.syncing = None;
        let ok = result.is_ok();
        if self.batch.synced(id, ok) {
            self.notify_download(id, true, Some(ok));
        }
        if let Some(task) = self.downloads.iter_mut().find(|t| t.id == id) {
            task.sync = match result {
                Ok(()) => SyncState::Synced,
                Err(why) => SyncState::Failed(why),
            };
        }
        self.record(&[]);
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
        self.record(&[]);
    }
}

pub fn view(app: &App) -> Element<'_, Action> {
    let mut bar = row![text("Downloads").size(18).width(Fill)].spacing(12).align_y(Center);
    if !app.history.is_recorded() {
        bar = bar.push(text("Not recorded in the history").size(13).style(theme::danger));
    }
    if !app.downloads.is_empty() {
        let clear = app.downloads.iter().any(|t| t.is_finished() && app.can_clear(t)).then_some(Action::ClearFinished);
        bar = bar.push(button(text("Clear finished").size(14)).padding([7, 16]).style(theme::secondary).on_press_maybe(clear));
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
        return column![bar, center(text("No downloads yet").style(theme::muted))].into();
    }
    let hidden = app.downloads.len() - app.listed().count();
    let mut list = column(app.listed().map(|t| entry(app, t))).spacing(10);
    if hidden > 0 {
        list = list.push(text(format!("{hidden} older downloads are not shown")).size(13).style(theme::muted));
    }
    column![bar, scrollable(container(list).padding([4, 20])).width(Fill).height(Fill)].into()
}

/// Rounded up, as "27s", "4m 12s" or "1h 04m"
fn duration(time: Duration) -> String {
    let seconds = time.as_secs_f64().ceil() as u64;
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s:02}s"),
        (h, m, _) => format!("{h}h {m:02}m"),
    }
}

fn entry<'a>(app: &App, task: &'a DownloadTask) -> Element<'a, Action> {
    let ink: theme::Ink = match task.status {
        DownloadStatus::Completed => theme::success,
        DownloadStatus::Failed => theme::danger,
        DownloadStatus::Downloading | DownloadStatus::Extracting | DownloadStatus::Choosing => theme::accent,
        _ => theme::muted,
    };
    let small = |line: String, ink: theme::Ink| text(line).size(13).style(ink);
    let mut status = row![small(task.status.to_string(), ink)].spacing(14);
    if let Some(mirror) = task.active_mirror() {
        status = status.push(small(mirror, theme::muted));
    }
    let running = matches!(task.status, DownloadStatus::Downloading | DownloadStatus::Extracting);
    let amount = match (task.bytes_downloaded, task.total_bytes) {
        (0, 0) => None,
        (done, total) if task.is_unfinished() && total > 0 => {
            let (unit, name) = download::unit(total);
            Some(format!("{} / {} {name}", download::amount_in(done, unit), download::amount_in(total, unit)))
        }
        (done, _) => Some(download::size(done)),
    };
    let speed = task.speed().map(|speed| format!("{}/s", download::size(speed as u64)));
    let left = task.time_left().map(|left| format!("{} left", duration(left)));
    let amount: Vec<String> = [amount, speed, left].into_iter().flatten().collect();
    status = status.push((!amount.is_empty()).then(|| small(amount.join(" · "), theme::muted)));
    let sync: Option<(String, theme::Ink)> = match &task.sync {
        SyncState::None if app.can_rsync() && task.can_sync() => Some(("Not synced".to_string(), theme::muted)),
        SyncState::None => None,
        SyncState::Queued => Some(("Waiting to sync".to_string(), theme::muted)),
        SyncState::Syncing => Some(("Syncing...".to_string(), theme::accent)),
        SyncState::Synced => Some(("Synced".to_string(), theme::success)),
        SyncState::Failed(why) => Some((format!("Sync failed: {why}"), theme::danger)),
    };
    status = status.push(sync.map(|(line, ink)| small(line, ink)));

    let mut lines = column![text(&task.title).size(15), status].spacing(6).width(Fill);
    if running {
        lines = lines.push(progress_bar(0.0..=100.0, task.progress_percent() as f32).girth(8).style(theme::progress));
    }
    if let Some(error) = &task.error {
        let ink: theme::Ink = match task.status {
            DownloadStatus::Failed => theme::danger,
            // What went not quite as asked, such as a damaged comic in a pack
            DownloadStatus::Completed => theme::warning,
            _ => theme::muted,
        };
        lines = lines.push(small(error.clone(), ink));
    }
    if let Some(saved) = &task.saved {
        lines = lines.push(small(config::short(&saved.folder), theme::muted));
    }

    let act = |label, action| button(text(label).size(13)).padding([5, 12]).style(theme::secondary).on_press(action);
    let mut entry = row![lines].spacing(12).align_y(Center);
    if task.is_choosing() {
        entry = entry.push(act("Choose books", Action::ChooseBooks(task.id)));
    }
    if task.is_unfinished() {
        entry = entry.push(act("Cancel", Action::Cancel(task.id)));
    }
    if app.peekable.contains(&task.id) {
        entry = entry.push(act("Peek", Action::Peek(task.id)));
    }
    if task.is_finished() && task.saved.is_some() {
        entry = entry.push(act("Show folder", Action::ShowFolder(task.id)));
    }
    if matches!(task.status, DownloadStatus::Failed | DownloadStatus::LinksSaved) {
        entry = entry.push(act("Open page", Action::OpenPage(task.id)));
    }
    if task.can_retry() && app.has_stopped(task) {
        entry = entry.push(act("Retry", Action::Retry(task.id)));
    }
    if app.can_clear(task) {
        entry = entry.push(act("Dismiss", Action::Dismiss(task.id)));
    }
    container(entry).padding(14).width(Fill).style(theme::panel).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_short() {
        for (seconds, expected) in [
            (0.2, "1s"),
            (27.0, "27s"),
            (59.0, "59s"),
            (59.5, "1m 00s"),
            (252.0, "4m 12s"),
            (3599.0, "59m 59s"),
            (3600.0, "1h 00m"),
            (3899.0, "1h 04m"),
            (86400.0, "24h 00m"),
        ] {
            assert_eq!(duration(Duration::from_secs_f64(seconds)), expected);
        }
    }
}
