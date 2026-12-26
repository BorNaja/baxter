//! The app without its window: messages go in, and the state is looked at. What the
//! tasks would do is fed in by hand, or by running the events of a download.

use super::downloads::events;
use super::state::{Action, App, Message, Setup, View};
use crate::comicvine::ComicVine;
use crate::config::AppConfig;
use crate::covers::Covers;
use crate::download::tests::{gated_server, into_dir, temp_dir, wait_for_parts};
use crate::download::{DownloadEvent, DownloadStatus, Outcome, Saved, http_client};
use crate::history::{History, State};
use crate::rsync::SyncState;
use crate::scraper::{Batch, ComicDetails, ComicResult, DownloadGroup, FeedSource};
use futures_util::StreamExt;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::oneshot;

fn app(dir: &Path, config: AppConfig) -> App {
    let config = AppConfig { output_dir: into_dir(dir).config.output_dir, use_local_staging: false, ..config };
    let client = http_client().unwrap();
    let (vine, covers) = (ComicVine::new(client.clone()), Covers::new(client.clone()));
    App::new(Setup { config, client, vine, covers, history: Some(dir.join("history.json")), warning: None }).0
}

fn act(app: &mut App, action: Action) {
    let _ = app.update(Message::Action(action));
}

fn comic(n: u32) -> ComicResult {
    ComicResult { title: format!("Saga #{n} (2012)"), page_url: format!("http://127.0.0.1:1/{n}"), ..ComicResult::default() }
}

/// Answer the last request with a page of one comic
fn show(app: &mut App, n: u32, next: u32, end: bool) {
    let batch = Batch { comics: vec![comic(n)], next, end };
    let _ = app.update(Message::Feed { id: app.last_id, result: Ok(batch) });
}

fn group(title: &str) -> DownloadGroup {
    DownloadGroup { heading: String::new(), title: title.into(), size: None, mirrors: Vec::new() }
}

/// Open the comic on the page and answer with what its page has
fn open(app: &mut App, groups: &[&str]) {
    act(app, Action::Open(0));
    let details = ComicDetails { title: "Saga".into(), groups: groups.iter().map(|g| group(g)).collect(), ..Default::default() };
    let _ = app.update(Message::Details { id: app.last_id, result: Ok(details) });
}

fn statuses(app: &App) -> Vec<DownloadStatus> {
    app.downloads.iter().map(|t| t.status.clone()).collect()
}

fn saved(dir: &Path) -> DownloadEvent {
    let saved = Saved { size: 1, folder: dir.into(), files: None, note: None, paths: vec![dir.join("a.cbz")] };
    DownloadEvent::Finished(Ok(Outcome::Saved(saved)))
}

#[test]
fn pages_turn_and_late_answers_are_ignored() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    show(&mut a, 1, 3, false);
    act(&mut a, Action::NextPage);
    let stale = a.last_id;
    act(&mut a, Action::Feed(FeedSource::Marvel));
    let _ = a.update(Message::Feed { id: stale, result: Ok(Batch { comics: vec![comic(9)], next: 9, end: false }) });
    assert_eq!(a.browse.comics, [comic(1)]);

    show(&mut a, 2, 2, false);
    act(&mut a, Action::NextPage);
    show(&mut a, 3, 5, true);
    assert_eq!(a.browse.comics, [comic(3)]);
    // The last page has no next one
    act(&mut a, Action::NextPage);
    assert!(a.browse.loading.is_none());
    act(&mut a, Action::PreviousPage);
    show(&mut a, 2, 2, false);
    // Nor has the first a previous one
    act(&mut a, Action::PreviousPage);
    assert!(a.browse.loading.is_none());

    // An error leaves what is shown
    act(&mut a, Action::NextPage);
    let _ = a.update(Message::Feed { id: a.last_id, result: Err(anyhow::anyhow!("offline")) });
    assert_eq!(a.browse.comics, [comic(2)]);
    assert!(a.error.as_deref().unwrap().contains("offline"));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ticked_books_are_queued_up_to_the_limit() {
    use DownloadStatus::{Cancelled, Completed, Downloading, Pending};
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    show(&mut a, 1, 2, true);
    open(&mut a, &["Book 1", "Book 2", "Book 3"]);
    // Nothing is ticked yet
    act(&mut a, Action::Download);
    assert!(a.downloads.is_empty() && a.detail.is_some());
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Tick(1));
    act(&mut a, Action::Download);
    assert!(a.detail.is_none());
    let books: Vec<_> = a.downloads.iter().map(|t| t.options.book.as_deref()).collect();
    assert_eq!(books, [Some("Book 1"), Some("Book 3")]);
    assert_eq!(statuses(&a), [Downloading, Pending]);

    let ids: Vec<u64> = a.downloads.iter().map(|t| t.id).collect();
    let _ = a.update(Message::Download { id: ids[0], event: saved(&dir) });
    assert_eq!(statuses(&a), [Completed, Downloading]);
    // The slot is free only once the download has stopped
    act(&mut a, Action::Cancel(ids[1]));
    assert_eq!((statuses(&a), a.active.len()), (vec![Completed, Cancelled], 1));
    let _ = a.update(Message::Download { id: ids[1], event: DownloadEvent::Finished(Ok(Outcome::Cancelled)) });
    assert!(a.active.is_empty());

    // A page of one book needs no choice
    open(&mut a, &["Saga"]);
    act(&mut a, Action::Download);
    assert_eq!(a.downloads[2].options.book, None);
    // One that finds several asks, and keeps its place in the history
    let id = a.downloads[2].id;
    let groups = vec![group("Book 1"), group("Book 2")];
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Ok(Outcome::Choose(groups))) });
    act(&mut a, Action::Show(View::Downloads));
    act(&mut a, Action::ChooseBooks(id));
    let details = ComicDetails { title: "Saga".into(), groups: vec![group("Book 1"), group("Book 2")], ..Default::default() };
    let _ = a.update(Message::Details { id: a.last_id, result: Ok(details) });
    act(&mut a, Action::Tick(1));
    act(&mut a, Action::Download);
    assert_eq!((a.downloads.len(), a.downloads[2].id), (3, id));
    assert_eq!(a.downloads[2].options.book.as_deref(), Some("Book 2"));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn syncs_run_one_at_a_time_and_only_with_a_destination() {
    let dir = temp_dir();
    let config = AppConfig { rsync_destination: "/nowhere".into(), max_concurrent_downloads: 2, ..AppConfig::default() };
    let mut a = app(&dir, config);
    show(&mut a, 1, 2, true);
    open(&mut a, &["Book 1", "Book 2"]);
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Download);
    let ids: Vec<u64> = a.downloads.iter().map(|t| t.id).collect();
    for id in &ids {
        let _ = a.update(Message::Download { id: *id, event: saved(&dir) });
    }
    let syncs = |a: &App| a.downloads.iter().map(|t| t.sync.clone()).collect::<Vec<_>>();
    assert_eq!(syncs(&a), [SyncState::None, SyncState::None]);
    let destination = std::mem::take(&mut a.config.rsync_destination);
    act(&mut a, Action::Sync);
    assert_eq!(syncs(&a), [SyncState::None, SyncState::None]);
    a.config.rsync_destination = destination;
    act(&mut a, Action::Sync);
    assert_eq!(syncs(&a), [SyncState::Syncing, SyncState::Queued]);
    let _ = a.update(Message::Synced { id: ids[0], result: Ok(()) });
    assert_eq!(syncs(&a), [SyncState::Synced, SyncState::Syncing]);
    let _ = a.update(Message::Synced { id: ids[1], result: Err("full".into()) });
    assert_eq!(syncs(&a), [SyncState::Synced, SyncState::Failed("full".into())]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A real download is stopped halfway, by closing the window or by the user
#[tokio::test]
async fn closing_keeps_the_partial_file_and_cancelling_removes_it() {
    for cancelled in [false, true] {
        let dir = temp_dir();
        let (url, _gate) = gated_server("Saga.cbz", b"0123456789").await;
        let mut a = app(&dir, AppConfig { verify_archives: false, ..AppConfig::default() });
        show(&mut a, 1, 2, true);
        a.browse.comics[0].page_url = url;
        open(&mut a, &["Saga"]);
        act(&mut a, Action::Download);

        // The same as in the task of the app, which nothing runs here
        let (cancel, stopped) = oneshot::channel();
        a.active[0].cancel = Some(cancel);
        let task = &a.downloads[0];
        let id = task.id;
        let stream = events(a.client.clone(), task.url.clone(), task.title.clone(), task.options.clone(), stopped);
        let mut stream = Box::pin(stream);
        while a.downloads[0].options.resume.is_none() {
            let event = tokio::time::timeout(Duration::from_secs(10), stream.next()).await.unwrap().unwrap();
            let _ = a.update(Message::Download { id, event });
        }
        wait_for_parts(&dir, 1).await;

        if cancelled {
            act(&mut a, Action::Cancel(id));
        }
        let _ = a.update(Message::Close);
        assert_eq!(a.downloads[0].options.keep_partial.load(Ordering::Relaxed), !cancelled);
        // A locked history is not written by anyone else meanwhile
        assert!(!History::load(dir.join("history.json")).0.is_recorded());
        while let Some(event) = stream.next().await {
            let _ = a.update(Message::Download { id, event });
        }
        assert!(a.active.is_empty());
        drop(a);

        wait_for_parts(&dir, usize::from(!cancelled)).await;
        let (history, _) = History::load(dir.join("history.json"));
        let entry = &history.entries[0];
        assert_eq!(entry.state, if cancelled { State::Cancelled } else { State::Downloading });
        assert_eq!(entry.resume().is_some(), !cancelled);
        drop(history);
        if !cancelled {
            // The next session goes on with it
            let a = app(&dir, AppConfig::default());
            assert_eq!(a.downloads[0].status, DownloadStatus::Downloading);
            assert!(a.downloads[0].options.resume.is_some());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
