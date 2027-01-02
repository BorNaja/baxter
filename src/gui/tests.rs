//! The app without its window: messages go in, and the state is looked at. What the
//! tasks would do is fed in by hand, or by running the events of a download.

use super::dashboard::{Filter, Mark, Order, Place, steps};
use super::downloads::events;
use super::keys::{self, Shortcut};
use super::marquee::Drag;
use super::peek::{Book, Page, Turn, Viewer};
use super::settings::{Edit, Field, NOTIFY, Section, look};
use super::state::{Action, App, Message, Setup, View};
use super::storage::{Item, Target};
use super::theme;
use crate::archive::tests::zip_of;
use crate::cbz::tests::page;
use crate::comicvine::ComicVine;
use crate::config::{self, AppConfig, NotifyMode, ThemeName, ViewMode};
use crate::covers::Covers;
use crate::diskcache::DiskCache;
use crate::download::tests::{gated_server, into_dir, serve_routes, temp_dir, wait_for_parts};
use crate::download::{DownloadEvent, DownloadStatus, MirrorState, Outcome, Resume, Saved, Step, http_client};
use crate::history::{History, State};
use crate::info::VineAnswer;
use crate::notify::Notice;
use crate::peek::Peek;
use crate::rsync::SyncState;
use crate::scraper::{Batch, ComicDetails, ComicResult, DownloadGroup, DownloadMirror, FeedSource, SourceType};
use crate::sort::SortBy;
use crate::storage::{Store, Usage};
use futures_util::{Stream, StreamExt};
use iced::keyboard::{self, Key, Location, Modifiers, key};
use iced::theme::Mode;
use iced::{Point, event, window};
use image::ImageFormat;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::oneshot;

fn app(dir: &Path, config: AppConfig) -> App {
    app_warned(dir, config, None)
}

/// With why the settings could not be read
fn app_warned(dir: &Path, config: AppConfig, warning: Option<String>) -> App {
    let mut app = starting(dir, config, warning);
    look_at_earlier(&mut app);
    app
}

/// Clean up the staging directories, which the app waits for
fn look_at_earlier(app: &mut App) {
    let found = app.look_at_earlier()();
    let _ = app.update(Message::Recovered(found));
}

/// An app that has just started, and still cleans up the staging directories
fn starting(dir: &Path, config: AppConfig, warning: Option<String>) -> App {
    let config = AppConfig {
        output_dir: into_dir(dir).config.output_dir,
        use_local_staging: false,
        // A start cleans it up, so it must not be the user's own
        staging_dir: dir.join("stage").to_str().unwrap().into(),
        ..config
    };
    let client = http_client().unwrap();
    let (vine, covers) = (ComicVine::new(client.clone()), Covers::new(client.clone()));
    let config_path = Some(dir.join("config.toml"));
    App::new(Setup { config, config_path, client, vine, covers, history: Some(dir.join("history.json")), warning }).0
}

fn act(app: &mut App, action: Action) {
    let _ = app.update(Message::Action(action));
    look_at_folders(app);
}

/// Answer the looks at the folders that are typed in the settings
fn look_at_folders(app: &mut App) {
    while app.folders.looking {
        let (asked, wrong) = (app.folders.asked, look(app.settings.folders()));
        let _ = app.update(Message::Folders { asked, wrong });
    }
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
    if app.detail.is_some() {
        act(app, Action::CloseDetail);
    }
    // Its page may have something else by now
    app.pages.clear();
    act(app, Action::Open(0));
    let details = ComicDetails { title: "Saga".into(), groups: groups.iter().map(|g| group(g)).collect(), ..Default::default() };
    let _ = app.update(Message::Details { id: app.last_id, result: Ok(details) });
}

fn click(app: &mut App, index: usize, modifiers: Modifiers) {
    // No click is the second one of a double click
    (app.browse.uncovered, app.browse.opened) = (None, None);
    let _ = app.update(Message::Modifiers(modifiers));
    act(app, Action::Click(index));
    let _ = app.update(Message::Modifiers(Modifiers::empty()));
}

/// Which comics are selected
fn selected(app: &App) -> Vec<usize> {
    (0..app.browse.comics.len()).filter(|i| app.browse.selection.has(&app.browse.comics[*i])).collect()
}

/// Select only these comics, in this order, and download them
fn queue(app: &mut App, indices: &[usize]) {
    act(app, Action::ClearSelection);
    indices.iter().for_each(|index| click(app, *index, Modifiers::COMMAND));
    // Not a double click that closed a dialog
    (app.browse.uncovered, app.browse.opened) = (None, None);
    act(app, Action::QueueSelected);
}

fn statuses(app: &App) -> Vec<DownloadStatus> {
    app.downloads.iter().map(|t| t.status.clone()).collect()
}

fn saved(dir: &Path) -> DownloadEvent {
    let saved = Saved { size: 1, folder: dir.into(), files: None, note: None, paths: vec![dir.join("a.cbz")] };
    DownloadEvent::Finished(Ok(Outcome::Saved(saved)))
}

/// Answer the last request with these comics
fn bring(app: &mut App, numbers: std::ops::Range<u32>, next: u32, end: bool) {
    let batch = Batch { comics: numbers.map(comic).collect(), next, end };
    let _ = app.update(Message::Feed { id: app.last_id, result: Ok(batch) });
}

/// With pages of 12 in the grid
fn config(view: ViewMode) -> AppConfig {
    AppConfig { view, grid_max_columns: None, grid_visible_rows: None, ..AppConfig::default() }
}

#[test]
fn the_title_has_the_name_and_version() {
    let version = super::NAME_AND_VERSION.strip_prefix("baxter ");
    assert_eq!(version, Some(env!("BAXTER_VERSION")));
}

#[test]
fn the_window_has_an_icon() {
    assert!(super::icon().is_some());
}

#[test]
fn pages_turn_and_late_answers_are_ignored() {
    let dir = temp_dir();
    let mut a = app(&dir, config(ViewMode::Grid));
    // More than a page: the rest is kept for the next one
    bring(&mut a, 0..18, 3, false);
    assert_eq!(a.browse.shown(), 0..12);
    act(&mut a, Action::NextPage);
    let stale = a.last_id;
    assert_eq!((a.browse.shown(), a.browse.loading.is_some()), (12..18, true));
    act(&mut a, Action::Feed(FeedSource::Marvel));
    let _ = a.update(Message::Feed { id: stale, result: Ok(Batch { comics: vec![comic(99)], next: 9, end: false }) });
    assert_eq!(a.browse.comics.len(), 18);

    bring(&mut a, 0..12, 2, false);
    act(&mut a, Action::NextPage);
    // The page stays until there is something of the next one
    assert_eq!(a.browse.shown(), 0..12);
    bring(&mut a, 12..15, 5, true);
    assert_eq!(a.browse.shown(), 12..15);
    // The last page has no next one
    act(&mut a, Action::NextPage);
    assert!(a.browse.loading.is_none());
    // Turning back needs no request, and the first has no previous one
    for _ in 0..2 {
        act(&mut a, Action::PreviousPage);
        assert_eq!((a.browse.shown(), a.browse.loading.is_some()), (0..12, false));
    }

    // An error leaves what is shown
    act(&mut a, Action::Feed(FeedSource::DC));
    let _ = a.update(Message::Feed { id: a.last_id, result: Err(anyhow::anyhow!("offline")) });
    assert_eq!(a.browse.comics.len(), 15);
    assert!(a.error.as_deref().unwrap().contains("offline"));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn placeholders_stand_for_the_comics_on_their_way() {
    let dir = temp_dir();
    for (view, page) in [(ViewMode::Scroll, 12), (ViewMode::Grid, 12), (ViewMode::List, 24)] {
        let mut a = app(&dir, config(view));
        assert_eq!(a.browse.drawn(), (0..0, page), "{view:?}");
        bring(&mut a, 0..page as u32, 2, false);
        assert_eq!(a.browse.drawn(), (0..page, 0), "{view:?}");
        let _ = a.update(Message::Action(Action::Scrolled { y: 50.0, height: 100.0, content: 1000.0, columns: 6, pitch: 600.0 }));

        // Another feed: not under its name what is of the old one, unless it fails
        act(&mut a, Action::Feed(FeedSource::Marvel));
        assert_eq!(a.browse.drawn(), (0..0, page), "{view:?}");
        let top = a.browse.covers().count();
        act(&mut a, Action::Scrolled { y: 0.0, height: 100.0, content: 100.0, columns: 6, pitch: 600.0 });
        assert_eq!(a.browse.covers().count(), top);
        let _ = a.update(Message::Feed { id: a.last_id, result: Err(anyhow::anyhow!("offline")) });
        assert_eq!(a.browse.drawn(), (0..page, 0), "{view:?}");

        act(&mut a, Action::NextPage);
        let scrolls = view == ViewMode::Scroll;
        assert_eq!(a.browse.drawn(), if scrolls { (0..page, 0) } else { (0..0, page) }, "{view:?}");
        // It came up short
        bring(&mut a, 100..103, 3, false);
        act(&mut a, Action::NextPage);
        assert_eq!(a.browse.drawn(), if scrolls { (0..page + 3, 0) } else { (page..page + 3, page - 3) }, "{view:?}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_short_page_is_filled_up_first() {
    let dir = temp_dir();
    let mut a = app(&dir, config(ViewMode::Grid));
    bring(&mut a, 0..5, 13, false);
    act(&mut a, Action::NextPage);
    bring(&mut a, 5..14, 20, true);
    assert_eq!(a.browse.shown(), 0..12);
    act(&mut a, Action::NextPage);
    assert_eq!((a.browse.shown(), a.browse.loading.is_some()), (12..14, false));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn scrolling_adds_below_until_the_end() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..12, 2, false);
    act(&mut a, Action::NextPage);
    let first = a.last_id;
    // The end is still near, but one request at a time is enough
    act(&mut a, Action::NextPage);
    assert_eq!(a.last_id, first);
    bring(&mut a, 12..24, 3, false);
    assert_eq!(a.browse.shown(), 0..24);
    // An error can be tried again
    act(&mut a, Action::NextPage);
    let _ = a.update(Message::Feed { id: a.last_id, result: Err(anyhow::anyhow!("offline")) });
    assert_eq!(a.browse.shown(), 0..24);
    act(&mut a, Action::NextPage);
    bring(&mut a, 24..26, 4, true);
    assert_eq!(a.browse.shown(), 0..26);
    act(&mut a, Action::NextPage);
    assert!(a.browse.loading.is_none());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_covers_near_the_screen_are_loaded() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    let comics = (0..100).map(|n| ComicResult { thumbnail_url: Some(n.to_string()), ..comic(n) }).collect();
    let _ = a.update(Message::Feed { id: a.last_id, result: Ok(Batch { comics, next: 2, end: true }) });
    act(&mut a, Action::Scrolled { y: 5000.0, height: 1000.0, content: 10_000.0, columns: 6, pitch: 600.0 });
    let covers: Vec<&str> = a.browse.covers().collect();
    assert_eq!((covers[0], covers.len()), ("36", 36));
    assert!(a.cover("50").is_some() && a.cover("0").is_none());
    // The list has none
    act(&mut a, Action::ViewAs(ViewMode::List));
    assert_eq!(a.browse.covers().count(), 0);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn switching_the_view_stays_near_the_same_comic() {
    let dir = temp_dir();
    let mut a = app(&dir, config(ViewMode::Scroll));
    bring(&mut a, 0..50, 5, false);
    // Comic 30 is on top
    act(&mut a, Action::Scrolled { y: 3000.0, height: 1000.0, content: 5000.0, columns: 6, pitch: 600.0 });
    act(&mut a, Action::ViewAs(ViewMode::Grid));
    assert_eq!((a.browse.shown(), a.browse.loading.is_some()), (24..36, false));
    act(&mut a, Action::ViewAs(ViewMode::List));
    assert_eq!(a.browse.shown(), 24..48);
    act(&mut a, Action::ViewAs(ViewMode::Scroll));
    assert_eq!(a.browse.shown(), 0..50);
    assert!(a.browse.covers().count() == 0 && a.browse.loading.is_none());
    // A feed on its way is asked for again, as pages have another size
    act(&mut a, Action::Feed(FeedSource::Marvel));
    let stale = a.last_id;
    act(&mut a, Action::ViewAs(ViewMode::List));
    assert!(a.last_id > stale && a.browse.loading.is_some());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_limits_of_the_grid_are_saved_and_used_at_once() {
    let dir = temp_dir();
    let path = dir.join("config.toml");
    let saved = || config::load(&path).unwrap().map(|c| (c.grid_max_columns, c.grid_visible_rows, c.convert_cbr));
    let mut a = app(&dir, AppConfig { view: ViewMode::Grid, ..AppConfig::default() });
    // Three rows of six
    assert_eq!(a.browse.drawn(), (0..0, 18));
    bring(&mut a, 0..60, 7, true);
    act(&mut a, Action::NextPage);
    act(&mut a, Action::NextPage);
    assert_eq!(a.browse.shown(), 36..54);
    act(&mut a, Action::Show(View::Settings));
    // Another edit is not saved with it, nor lost
    edit(&mut a, Edit::Set(|c| c.convert_cbr = true));
    edit(&mut a, Edit::Columns(Some(4)));
    assert_eq!((saved(), a.settings.is_dirty(), a.config.convert_cbr), (Some((Some(4), Some(3), false)), true, false));
    // The page that has the comic that was on top
    assert_eq!((a.browse.shown(), a.view), (36..48, View::Settings));
    edit(&mut a, Edit::Rows(Some(5)));
    assert_eq!((saved(), a.browse.shown()), (Some((Some(4), Some(5), false)), 20..40));
    edit(&mut a, Edit::Rows(None));
    assert_eq!((saved(), a.browse.shown()), (Some((Some(4), None, false)), 12..24));
    edit(&mut a, Edit::Discard);
    assert_eq!((a.config.grid_max_columns, a.settings.is_dirty()), (Some(4), false));

    // All that was loaded stays if it scrolls
    act(&mut a, Action::ViewAs(ViewMode::Scroll));
    edit(&mut a, Edit::Rows(Some(1)));
    assert_eq!(a.browse.shown(), 0..60);
    clear_item(&mut a, Item::Settings);
    assert_eq!(saved(), Some((Some(6), Some(3), false)));
    act(&mut a, Action::ViewAs(ViewMode::Grid));
    assert_eq!(a.browse.shown().len(), 18);

    // One that cannot be written is still tried out, and can be taken back
    a.config_path = Some(dir.clone());
    edit(&mut a, Edit::Columns(Some(2)));
    assert!(a.settings.note.as_ref().is_some_and(|(_, note)| note.is_err()) && a.settings.can_save());
    assert_eq!(a.browse.shown().len(), 6);
    edit(&mut a, Edit::Discard);
    assert_eq!(a.browse.shown().len(), 18);
    // Nor is a broken file replaced without "Save"
    a.config_path = Some(path.clone());
    std::fs::write(&path, "[").unwrap();
    a.config_warning = Some("broken".into());
    edit(&mut a, Edit::Columns(None));
    assert_eq!((std::fs::read_to_string(&path).unwrap().as_str(), a.settings.can_save()), ("[", true));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_touchpad_speed_is_tried_out_before_it_is_saved() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { touchpad_scroll_speed: 1.5, ..AppConfig::default() });
    edit(&mut a, Edit::TouchpadSpeed(2.300_000_000_4));
    assert_eq!((a.settings.touchpad_speed(), a.config.touchpad_scroll_speed, a.settings.can_save()), (2.3, 1.5, true));
    edit(&mut a, Edit::Discard);
    assert_eq!((a.settings.touchpad_speed(), a.settings.is_dirty()), (1.5, false));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_and_cancelled_downloads_are_retried_once_stopped() {
    use DownloadStatus::{Cancelled, Downloading, Failed};
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    show(&mut a, 1, 2, true);
    open(&mut a, &["Saga"]);
    act(&mut a, Action::Download);
    let id = a.downloads[0].id;
    // Neither while it runs, nor before a cancelled one has stopped
    act(&mut a, Action::Retry(id));
    act(&mut a, Action::Cancel(id));
    act(&mut a, Action::Retry(id));
    act(&mut a, Action::Dismiss(id));
    assert_eq!(statuses(&a), [Cancelled]);
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Ok(Outcome::Cancelled)) });
    act(&mut a, Action::Retry(id));
    assert_eq!((statuses(&a), a.active.len()), (vec![Downloading], 1));

    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Err(anyhow::anyhow!("offline"))) });
    assert_eq!((statuses(&a), a.downloads[0].error.as_deref()), (vec![Failed], Some("offline")));
    act(&mut a, Action::Retry(id));
    assert_eq!((statuses(&a), a.downloads[0].error.as_deref()), (vec![Downloading], None));
    let _ = a.update(Message::Download { id, event: saved(&dir) });
    // Nothing to retry
    act(&mut a, Action::Retry(id));
    assert_eq!(statuses(&a), [DownloadStatus::Completed]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_retry_uses_the_settings_as_they_are_now() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    show(&mut a, 1, 2, true);
    open(&mut a, &["Saga #1 (2012)", "2"]);
    act(&mut a, Action::Tick(0));
    act(&mut a, Action::Download);
    let id = a.downloads[0].id;
    let fail = |a: &mut App, part: &Path| {
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::fs::write(part, "123").unwrap();
        let resume = Resume { part: part.into(), url: "u".into(), total: 9 };
        let _ = a.update(Message::Download { id, event: DownloadEvent::Started { resume, offset: 3 } });
        let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Err(anyhow::anyhow!("offline"))) });
        assert_eq!(statuses(a), [DownloadStatus::Failed]);
    };

    // Staged where the new settings stage too, so it is gone on with
    a.downloads[0].meta.volume_id = Some(7);
    let staged = dir.join("stage/baxter-1-0/a.part");
    fail(&mut a, &staged);
    let new = dir.join("new");
    a.config.output_dir = new.to_str().unwrap().into();
    a.config.convert_cbr = true;
    act(&mut a, Action::Retry(id));
    let task = &a.downloads[0];
    assert_eq!((statuses(&a), task.bytes_downloaded), (vec![DownloadStatus::Downloading], 3));
    assert_eq!(task.options.config, a.config);
    assert_eq!((task.options.book.as_deref(), task.meta.volume_id), (Some("Saga #1 (2012)"), Some(7)));
    assert!(task.options.resumable && task.options.resume.as_ref().is_some_and(|r| r.part == staged));

    // Staged where the new settings do not, but still there
    let old = dir.join("old/baxter-1-2/a.part");
    fail(&mut a, &old);
    act(&mut a, Action::Retry(id));
    let task = &a.downloads[0];
    assert_eq!((task.options.resume.as_ref().map(|r| &r.part), task.bytes_downloaded), (Some(&old), 3));
    assert_eq!(task.options.config.staging_dir, dir.join("old").to_str().unwrap());

    // Not in a directory that baxter would have made
    let elsewhere = new.join("baxter-comics/a.part");
    fail(&mut a, &elsewhere);
    a.config.output_dir = dir.to_str().unwrap().into();
    act(&mut a, Action::Retry(id));
    assert_eq!((a.downloads[0].options.resume.clone(), a.downloads[0].bytes_downloaded), (None, 0));
    assert!(!elsewhere.exists());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_partial_file_in_an_earlier_staging_directory_is_gone_on_with() {
    // Where it is, whether it is gone at the next start, and whether that goes on with it
    for (work, gone, found) in [("baxter-1-0", false, true), ("baxter-1-0", true, false), ("baxter-comics", false, false)] {
        let dir = temp_dir();
        let mut a = downloading(&dir, AppConfig::default());
        let (id, old, current) = (a.downloads[0].id, dir.join("old"), a.config.staging_dir.clone());
        let part = old.join(work).join("a.part");
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::fs::write(&part, "123").unwrap();
        let resume = Resume { part: part.clone(), url: "u".into(), total: 9 };
        let _ = a.update(Message::Download { id, event: DownloadEvent::Started { resume, offset: 0 } });
        drop(a);
        if gone {
            std::fs::remove_dir_all(&old).unwrap();
        }

        let mut a = app(&dir, AppConfig::default());
        let task = &a.downloads[0];
        assert_eq!(task.status, DownloadStatus::Downloading, "{work} {gone}");
        assert_eq!(task.options.resume.as_ref().map(|r| &r.part), found.then_some(&part), "{work} {gone}");
        assert_eq!(task.bytes_downloaded, if found { 3 } else { 0 });
        let staging = if found { old.to_str().unwrap() } else { &current };
        assert_eq!((task.options.config.staging_dir.as_str(), &a.config.staging_dir), (staging, &current));
        if found {
            assert!(task.options.resume.as_ref().unwrap().fits(&task.options.config));
            // So it can also be removed
            a.active.clear();
            act(&mut a, Action::Cancel(id));
            assert!(!part.exists());
        }
        drop(a);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_partial_file_beside_saved_links_outlasts_the_session() {
    let dir = temp_dir();
    let mut a = downloading(&dir, AppConfig::default());
    let id = a.downloads[0].id;
    let part = dir.join("stage/baxter-1-0/a.part");
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "123").unwrap();
    let resume = Resume { part: part.clone(), url: "u".into(), total: 9 };
    let links = DownloadEvent::Finished(Ok(Outcome::LinksSaved(dir.join("links.txt"))));
    for event in [DownloadEvent::Started { resume, offset: 0 }, links] {
        let _ = a.update(Message::Download { id, event });
    }
    // Twice, as the first start records it anew
    for _ in 0..2 {
        drop(a);
        a = app(&dir, AppConfig::default());
        assert_eq!(statuses(&a), [DownloadStatus::LinksSaved]);
        assert!(part.is_file() && a.downloads[0].options.resume.is_some());
    }
    act(&mut a, Action::Dismiss(id));
    assert!(!part.exists());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cleared_downloads_leave_the_list_but_not_the_history() {
    use DownloadStatus::{Downloading, Failed};
    let dir = temp_dir();
    let config = AppConfig { rsync_destination: "/nowhere".into(), max_concurrent_downloads: 4, ..AppConfig::default() };
    let mut a = app(&dir, config);
    show(&mut a, 1, 2, true);
    open(&mut a, &["Saga #1 (2012)", "2", "3", "4"]);
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Download);
    let ids: Vec<u64> = a.downloads.iter().map(|t| t.id).collect();
    for id in &ids[..2] {
        let _ = a.update(Message::Download { id: *id, event: saved(&dir) });
    }
    let _ = a.update(Message::Download { id: ids[2], event: DownloadEvent::Finished(Err(anyhow::anyhow!("offline"))) });
    a.downloads[1].sync = SyncState::Syncing;

    // Neither the failed one, nor what still syncs or runs
    act(&mut a, Action::ClearFinished);
    let left = |a: &App| a.downloads.iter().map(|t| t.id).collect::<Vec<_>>();
    assert_eq!(left(&a), ids[1..]);
    act(&mut a, Action::Dismiss(ids[1]));
    act(&mut a, Action::Dismiss(ids[3]));
    assert_eq!(left(&a), ids[1..]);
    act(&mut a, Action::Dismiss(ids[2]));
    assert_eq!(left(&a), [ids[1], ids[3]]);
    // The comic still counts as owned, on any page but the one it is a part of
    assert!(a.owned("Saga #1 (2012)", "http://127.0.0.1:1/other").is_some());
    assert!(!History::load(dir.join("history.json")).0.is_recorded(), "the lock is still held");
    drop(a);

    let (history, _) = History::load(dir.join("history.json"));
    let cleared: Vec<bool> = history.entries.iter().map(|e| e.cleared_from_ui).collect();
    assert_eq!(cleared, [true, false, true, false]);
    assert_eq!((history.entries[2].task().status, history.entries[2].part.clone()), (Failed, None));
    drop(history);
    let a = app(&dir, AppConfig::default());
    assert_eq!((left(&a), a.downloads[1].status.clone()), (vec![ids[1], ids[3]], Downloading));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn notices_follow_the_settings() {
    let failed = || DownloadEvent::Finished(Err(anyhow::anyhow!("offline")));
    // What is told after the first download, and after both
    let cases = [
        (true, NotifyMode::QueueComplete, vec![], vec!["1 finished & synced, 1 failed"]),
        (true, NotifyMode::PerDownload, vec!["Download failed"], vec!["Download finished & synced"]),
        (false, NotifyMode::QueueComplete, vec![], vec![]),
        (false, NotifyMode::PerDownload, vec![], vec![]),
    ];
    for (notifications, notify_mode, first, second) in cases {
        let dir = temp_dir();
        let config = AppConfig { rsync_destination: "/nowhere".into(), rsync_auto_sync: true, ..AppConfig::default() };
        let mut a = app(&dir, AppConfig { notifications, notify_mode, ..config });
        show(&mut a, 1, 2, true);
        open(&mut a, &["1", "2"]);
        act(&mut a, Action::TickAll);
        act(&mut a, Action::Download);
        let ids: Vec<u64> = a.downloads.iter().map(|t| t.id).collect();
        let told = |a: &mut App| {
            let text = |n: Notice| if notify_mode == NotifyMode::PerDownload { n.title } else { n.body };
            a.take_notices().into_iter().map(text).collect::<Vec<_>>()
        };
        let _ = a.download_event(ids[0], failed());
        assert_eq!(told(&mut a), first);
        let _ = a.download_event(ids[1], saved(&dir));
        assert!(told(&mut a).is_empty(), "its sync still runs");
        a.finish_sync(ids[1], Ok(()));
        assert_eq!(told(&mut a), second);
        assert!(told(&mut a).is_empty());
        drop(a);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Answer all that the viewer asks for, as its tasks would
async fn settle(a: &mut App, path: &Path) {
    if a.peek.as_ref().is_some_and(|v| v.files.is_empty()) {
        let files = crate::peek::files(&a.downloads[0]).and_then(crate::peek::present);
        let _ = a.update(Message::PeekFound { id: a.last_id, result: files });
    }
    if let Some(Viewer { book: Book::Opening, .. }) = &a.peek {
        let _ = a.update(Message::PeekOpened { id: a.last_id, result: Peek::open(path.into()).await });
    }
    while let Some(Viewer { book: Book::Open(book), decoding: Some(index), .. }) = &a.peek {
        let (index, page) = (*index, Page::decode(book, *index).await);
        let _ = a.update(Message::PeekPage { id: a.last_id, index, page });
    }
}

#[tokio::test]
async fn peek_keeps_only_the_pages_around() {
    let dir = temp_dir();
    let image = page(4, 6, ImageFormat::Png);
    let names: Vec<String> = (0..6).map(|n| format!("{n}.png")).collect();
    let mut pages: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &image[..])).collect();
    pages[3].1 = b"junk";
    std::fs::write(dir.join("a.cbz"), zip_of(&pages)).unwrap();
    std::fs::write(dir.join("b.cbz"), b"no zip").unwrap();

    let mut a = app(&dir, AppConfig::default());
    show(&mut a, 1, 2, true);
    open(&mut a, &["Saga"]);
    act(&mut a, Action::Download);
    let id = a.downloads[0].id;
    act(&mut a, Action::Peek(id));
    assert!(a.peek.is_none() && !a.peekable.contains(&id));
    a.error = None;
    let paths = vec![dir.join("a.cbz"), dir.join("b.cbz")];
    let files = Saved { size: 1, folder: dir.clone(), files: None, note: None, paths };
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Ok(Outcome::Saved(files))) });
    assert!(a.looking && a.peekable.is_empty());
    let _ = a.update(Message::Peekable([id].into()));
    assert!(a.peekable.contains(&id));

    let there = |a: &App| {
        let viewer = a.peek.as_ref().unwrap();
        (viewer.index, viewer.pages.keys().copied().collect::<Vec<_>>())
    };
    let steps = [
        (Action::Peek(id), 0, vec![0, 1]),
        (Action::Turn(Turn::Previous), 0, vec![0, 1]),
        (Action::Turn(Turn::Next), 1, vec![0, 1, 2]),
        (Action::Turn(Turn::Next), 2, vec![1, 2, 3]),
        (Action::Turn(Turn::Last), 5, vec![4, 5]),
        (Action::Turn(Turn::Next), 5, vec![4, 5]),
        (Action::Turn(Turn::First), 0, vec![0, 1]),
    ];
    for (action, index, cached) in steps {
        act(&mut a, action);
        settle(&mut a, &dir.join("a.cbz")).await;
        assert_eq!(there(&a), (index, cached));
    }
    // Leafing on does not wait for the page, nor does it queue up those passed
    for _ in 0..3 {
        act(&mut a, Action::Turn(Turn::Next));
    }
    let viewer = a.peek.as_ref().unwrap();
    assert_eq!((viewer.index, viewer.decoding), (3, Some(2)));

    // A broken page or file is said to be so, and does not crash
    act(&mut a, Action::PeekFile(0));
    settle(&mut a, &dir.join("a.cbz")).await;
    for _ in 0..3 {
        act(&mut a, Action::Turn(Turn::Next));
        settle(&mut a, &dir.join("a.cbz")).await;
    }
    assert!(a.peek.as_ref().unwrap().pages[&3].image.is_err());
    act(&mut a, Action::PeekFile(1));
    settle(&mut a, &dir.join("b.cbz")).await;
    assert_eq!(there(&a), (0, vec![]));
    act(&mut a, Action::Turn(Turn::Last));
    act(&mut a, Action::ClosePeek);
    assert!(a.peek.is_none());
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
    // Beside the results it stays open, with nothing ticked
    assert!(a.detail.as_ref().unwrap().picker.as_ref().unwrap().chosen().is_empty());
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
    assert!(a.detail.is_none(), "a dialog closes");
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

#[test]
fn nothing_queued_runs_without_the_settings() {
    let dir = temp_dir();
    let config = AppConfig { rsync_destination: "/nowhere".into(), rsync_auto_sync: true, ..AppConfig::default() };
    std::fs::write(dir.join("a.cbz"), "a").unwrap();
    let mut a = app(&dir, config.clone());
    show(&mut a, 1, 2, true);
    open(&mut a, &["Book 1", "Book 2"]);
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Download);
    let id = a.downloads[0].id;
    let _ = a.update(Message::Download { id, event: saved(&dir) });
    drop(a);

    let states = |a: &App| (statuses(a), a.downloads[0].sync.clone(), a.active.len(), a.syncing.is_some());
    let a = app_warned(&dir, AppConfig::default(), Some("broken".into()));
    assert_eq!((a.config_warning.as_deref(), &a.error), (Some("broken"), &None));
    assert_eq!(states(&a), (vec![DownloadStatus::Completed, DownloadStatus::Pending], SyncState::Queued, 0, false));
    drop(a);
    // Once the file is mended, all of it goes on
    let a = app(&dir, config);
    assert_eq!(states(&a), (vec![DownloadStatus::Completed, DownloadStatus::Downloading], SyncState::Syncing, 1, true));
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
        let _ = a.update(Message::RequestQuit);
        // One that is cancelled already is nothing to ask about
        assert_eq!((a.quitting.is_some(), a.closing), (!cancelled, cancelled));
        act(&mut a, Action::CloseAnyway);
        assert!(a.closing);
        // More requests change nothing
        let _ = a.update(Message::RequestQuit);
        let _ = a.update(Message::Close);
        assert_eq!(a.active.len(), 1);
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

fn edit(a: &mut App, edit: Edit) {
    act(a, Action::Settings(edit));
}

fn type_in(a: &mut App, field: Field, value: &str) {
    edit(a, Edit::Type(field, value.into()));
}

fn wrong(a: &App) -> Vec<Field> {
    a.settings.errors.iter().map(|(field, _)| *field).collect()
}

#[test]
fn settings_are_checked_as_they_are_typed() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    std::fs::write(dir.join("file"), "").unwrap();
    let file = dir.join("file/below").display().to_string();
    let new = dir.join("new/folder").display().to_string();
    let cases: [(Field, &[&str], &[&str]); 14] = [
        (Field::OutputDir, &["", "~/Comics", &new], &["Comics", "~other/x", &file]),
        (Field::StagingDir, &["", &new], &["./x", &file]),
        (Field::Concurrent, &["1", " 5 "], &["", "0", "6", "x", "-1"]),
        (Field::CoverCache, &["0", "100"], &["", "1.5", "99999999999999999999"]),
        (Field::Year, &["", "2020"], &["20", "abc"]),
        (Field::MinIssue, &["", "0", "12"], &["-1", "1000000"]),
        (Field::MaxIssue, &["", "12"], &["x"]),
        (Field::Dimension, &["512", "8192"], &["", "511", "8193"]),
        (Field::Quality, &["50", "98"], &["", "49", "99", "300"]),
        (Field::VineKey, &["", "abc"], &[]),
        (Field::KomgaUrl, &["", "http://nas:25600", "https://x/komga/"], &["nas:25600", "nas", "ftp://nas", "http://nas/?a=1"]),
        (Field::KomgaKey, &["", "abc-1"], &["secret key", "secrét"]),
        (Field::Destination, &["", "nas:/comics", "rsync://h/m", "h::m", "~/x"], &["nas", "./x"]),
        (Field::ExtraArgs, &["", "-e 'ssh -p 2'"], &["-e 'ssh", "x\\"]),
    ];
    // On Windows, "C:" reads as a host, as it does to rsync
    let local: (Field, &[&str], &[&str]) = (Field::Destination, &["/mnt/x"], &[&file]);
    let cases = cases.into_iter().chain(cfg!(unix).then_some(local));
    // Shows all the fields
    a.config.optimize_images = true;
    edit(&mut a, Edit::Discard);
    for (field, good, bad) in cases {
        for value in good {
            type_in(&mut a, field, value);
            assert_eq!(wrong(&a), [], "{field:?} {value}");
        }
        for value in bad {
            type_in(&mut a, field, value);
            assert_eq!(wrong(&a), [field], "{field:?} {value}");
            // What is wrong is not saved
            edit(&mut a, Edit::Save);
            assert!(a.settings.is_dirty() && !dir.join("config.toml").exists());
        }
        if field == Field::KomgaKey {
            assert!(!a.settings.errors[0].1.contains("secr"), "a key is not repeated");
        }
        edit(&mut a, Edit::Discard);
    }
    type_in(&mut a, Field::MinIssue, "5");
    type_in(&mut a, Field::MaxIssue, "4");
    assert_eq!(wrong(&a), [Field::MaxIssue]);
    let typed = Action::Settings(Edit::Type(Field::KomgaKey, "secret".into()));
    assert!(!format!("{typed:?}").contains("secret"));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn edits_wait_for_save_and_can_be_taken_back() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { comicvine_api_key: "key".into(), optimize_images: true, ..AppConfig::default() });
    let before = a.config.clone();
    assert!(!a.settings.is_dirty());
    // Typed and undone by hand
    type_in(&mut a, Field::Quality, "7");
    assert!(a.settings.is_dirty());
    type_in(&mut a, Field::Quality, "85");
    assert!(!a.settings.is_dirty());
    edit(&mut a, Edit::Set(|c| c.convert_cbr ^= true));
    act(&mut a, Action::Show(View::Browse));
    act(&mut a, Action::Show(View::Settings));
    assert!(a.settings.is_dirty() && a.config == before);
    type_in(&mut a, Field::Quality, "7");
    edit(&mut a, Edit::Discard);
    assert!(!a.settings.is_dirty() && a.settings.errors.is_empty());
    assert!(a.config == before && !dir.join("config.toml").exists());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn another_section_keeps_the_edits_and_takes_back_the_question() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { comicvine_api_key: "key".into(), ..AppConfig::default() });
    act(&mut a, Action::Show(View::Settings));
    assert_eq!(a.section, Section::Downloads);
    type_in(&mut a, Field::Concurrent, "9");
    edit(&mut a, Edit::Set(|c| c.convert_cbr = true));
    edit(&mut a, Edit::Theme(ThemeName::Nord));
    act(&mut a, Action::Section(Section::Data));
    for target in [Target::One(Item::Settings), Target::One(Item::History), Target::All] {
        ask(&mut a, target);
        act(&mut a, Action::Section(Section::Integrations));
        assert_eq!((a.section, a.storage.asking), (Section::Integrations, None));
        // The answer to a question that is gone
        act(&mut a, Action::Section(Section::Data));
        edit(&mut a, Edit::Clear(target));
        ask(&mut a, target);
        press(&mut a, Modifiers::empty(), ESCAPE);
        assert_eq!((a.section, a.storage.asking), (Section::Data, None));
    }
    // Neither what is wrong nor what is right was lost, also after another view
    act(&mut a, Action::Show(View::Browse));
    act(&mut a, Action::Show(View::Settings));
    assert_eq!((a.section, wrong(&a), a.settings.theme()), (Section::Data, vec![Field::Concurrent], ThemeName::Nord));
    assert!(a.settings.is_dirty() && !dir.join("config.toml").exists());
    type_in(&mut a, Field::Concurrent, "3");

    // Nor does it take back a save that waits for a look at the folders
    let _ = a.update(Message::Action(Action::Settings(Edit::Save)));
    let _ = a.update(Message::Action(Action::Section(Section::Appearance)));
    look_at_folders(&mut a);
    let saved = config::load(&dir.join("config.toml")).unwrap().unwrap();
    assert_eq!((saved.max_concurrent_downloads, saved.convert_cbr, saved.theme), (3, true, ThemeName::Nord));
    assert_eq!((a.section, a.settings.is_dirty()), (Section::Appearance, false));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_broken_config_is_said_until_it_is_replaced() {
    let dir = temp_dir();
    let path = dir.join("config.toml");
    let files = |kind: &str| {
        let names = std::fs::read_dir(&dir).unwrap().flatten().map(|f| f.file_name().into_string().unwrap());
        names.filter(|name| name.contains(kind)).count()
    };
    std::fs::write(&path, "komga_api_key = \"SEKRET\"\nauto_unzip = \"SEKRET\"\n").unwrap();
    std::fs::write(dir.join("history.json"), "{ cut off").unwrap();
    let (config, warning) = super::settings(Some(&path));
    let said = warning.clone().unwrap();
    assert!(said.contains("line 2") && said.contains("is kept") && !said.contains("SEKRET"), "{said}");
    let mut a = app_warned(&dir, config, warning);
    // Neither hides the other
    assert!(a.error.as_ref().unwrap().contains("history") && a.config_warning.is_some());
    let _ = a.update(Message::Feed { id: a.last_id, result: Err(anyhow::anyhow!("offline")) });
    act(&mut a, Action::DismissError);
    assert_eq!((a.config_warning.as_ref(), &a.error), (Some(&said), &None));

    // Mended by hand meanwhile
    let mended = "komga_api_key = \"SEKRET\"\n";
    std::fs::write(&path, mended).unwrap();
    type_in(&mut a, Field::Quality, "71");
    edit(&mut a, Edit::Save);
    assert!(a.config_warning.is_none());
    let note = a.settings.note.clone().unwrap().1.unwrap();
    assert!(note.contains("changed outside baxter") && note.contains("config.backup-"), "{note}");
    assert_eq!((files("backup"), files("config.corrupt")), (1, 0));
    // What baxter wrote itself needs no copy
    type_in(&mut a, Field::Quality, "72");
    edit(&mut a, Edit::Save);
    assert_eq!(files("backup"), 1);
    // Broken since
    std::fs::write(&path, "[").unwrap();
    type_in(&mut a, Field::Quality, "73");
    edit(&mut a, Edit::Save);
    assert_eq!((files("backup"), files("config.corrupt")), (1, 1));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn hidden_settings_keep_their_text_but_never_hold_up_saving() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { optimize_images: true, ..AppConfig::default() });
    let flip = |a: &mut App| edit(a, Edit::Set(|c| c.optimize_images ^= true));
    type_in(&mut a, Field::Quality, "7");
    type_in(&mut a, Field::Dimension, "1024");
    assert_eq!((wrong(&a), a.settings.can_save()), (vec![Field::Quality], false));
    flip(&mut a);
    assert_eq!((wrong(&a), a.settings.can_save()), (vec![], true));
    // What was typed is back with the switch, and so is what is wrong with it
    flip(&mut a);
    assert_eq!((wrong(&a), a.settings.can_save()), (vec![Field::Quality], false));

    // The one that is wrong keeps its saved value
    flip(&mut a);
    edit(&mut a, Edit::Save);
    let saved = config::load(&dir.join("config.toml")).unwrap().unwrap();
    assert_eq!((saved.optimize_images, saved.optimize_quality, saved.optimize_max_dimension), (false, 85, 1024));
    assert!(!a.settings.is_dirty());

    // Nothing to save, as it could not be
    flip(&mut a);
    type_in(&mut a, Field::Quality, "7");
    flip(&mut a);
    assert!(!a.settings.is_dirty());
    // Other mistakes still count
    type_in(&mut a, Field::Concurrent, "9");
    assert_eq!((wrong(&a), a.settings.can_save()), (vec![Field::Concurrent], false));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn notifications_are_one_choice_but_two_settings() {
    use NotifyMode::{PerDownload, QueueComplete};
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    let [off, all, each] = NOTIFY.map(|(_, _, pick)| pick);
    // Off keeps the mode that was saved last
    for (pick, expected) in [
        (each, (true, PerDownload)),
        (off, (false, PerDownload)),
        (all, (true, QueueComplete)),
        (off, (false, QueueComplete)),
        (each, (true, PerDownload)),
    ] {
        edit(&mut a, Edit::Set(pick));
        edit(&mut a, Edit::Save);
        let saved = config::load(&dir.join("config.toml")).unwrap().unwrap();
        assert_eq!((saved.notifications, saved.notify_mode), expected);
        // The one that is then shown as picked
        let shown = NOTIFY.iter().filter(|(_, mode, _)| *mode == saved.notifications.then_some(saved.notify_mode));
        assert_eq!(shown.map(|(_, mode, _)| *mode).collect::<Vec<_>>(), [expected.0.then_some(expected.1)]);
        assert!(!a.settings.is_dirty());
    }

    // Not one that was only tried
    edit(&mut a, Edit::Set(off));
    edit(&mut a, Edit::Save);
    edit(&mut a, Edit::Set(all));
    assert!(a.settings.is_dirty());
    edit(&mut a, Edit::Set(off));
    assert!(!a.settings.is_dirty());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_theme_shows_at_once_but_is_kept_only_once_saved() {
    let dir = temp_dir();
    let path = dir.join("config.toml");
    let mut a = app(&dir, AppConfig { theme: ThemeName::Nord, ..AppConfig::default() });
    let shown = |a: &App, name: ThemeName| a.theme() == theme::theme(name);
    assert!(shown(&a, ThemeName::Nord));
    act(&mut a, Action::Show(View::Settings));
    edit(&mut a, Edit::Theme(ThemeName::Light));
    assert!(shown(&a, ThemeName::Light) && a.settings.is_dirty());
    // In the other views too, until it is saved or taken back
    act(&mut a, Action::Show(View::Browse));
    assert!(shown(&a, ThemeName::Light) && a.settings.is_dirty());
    assert!(a.config.theme == ThemeName::Nord && !path.exists());
    edit(&mut a, Edit::Discard);
    assert!(shown(&a, ThemeName::Nord) && !a.settings.is_dirty());

    edit(&mut a, Edit::Theme(ThemeName::Dracula));
    edit(&mut a, Edit::Save);
    assert!(shown(&a, ThemeName::Dracula) && !a.settings.is_dirty());
    assert_eq!(config::load(&path).unwrap().unwrap().theme, ThemeName::Dracula);
    // One that is not saved is gone with the window
    edit(&mut a, Edit::Theme(ThemeName::Light));
    let _ = a.update(Message::Close);
    assert_eq!(config::load(&path).unwrap().unwrap().theme, ThemeName::Dracula);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_the_system_theme_follows_the_desktop() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { theme: ThemeName::System, ..AppConfig::default() });
    let dark = |a: &App| a.theme() == theme::theme(ThemeName::Dark);
    assert!(dark(&a));
    for (mode, is_dark) in [(Mode::Light, false), (Mode::Dark, true), (Mode::Light, false), (Mode::None, true)] {
        let _ = a.update(Message::SystemTheme(mode));
        assert_eq!(dark(&a), is_dark, "{mode:?}");
    }
    let _ = a.update(Message::SystemTheme(Mode::Light));
    edit(&mut a, Edit::Theme(ThemeName::Dark));
    assert!(dark(&a));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saving_writes_every_setting_and_says_how_it_went() {
    let dir = temp_dir();
    let path = dir.join("config.toml");
    let changed = AppConfig { max: Some(9), ..config::tests::changed() };
    let mut a = app(&dir, changed.clone());
    type_in(&mut a, Field::Quality, "71");
    edit(&mut a, Edit::Save);
    let expected = AppConfig {
        optimize_quality: 71,
        output_dir: a.config.output_dir.clone(),
        staging_dir: a.config.staging_dir.clone(),
        use_local_staging: false,
        ..changed
    };
    assert_eq!((config::load(&path).unwrap(), &a.config), (Some(expected.clone()), &expected));
    let (id, note) = a.settings.note.clone().unwrap();
    assert_eq!(note.as_deref(), Ok("Settings saved"));
    // An older timer does not take the note away
    let _ = a.update(Message::SettingsNoteOver(id - 1));
    assert!(a.settings.note.is_some() && !a.settings.is_dirty());
    let _ = a.update(Message::SettingsNoteOver(id));
    assert!(a.settings.note.is_none());

    // Nothing changes if the file cannot be written
    a.config_path = Some(dir.clone());
    type_in(&mut a, Field::Quality, "72");
    type_in(&mut a, Field::KomgaKey, "secret");
    edit(&mut a, Edit::Save);
    let (_, note) = a.settings.note.clone().unwrap();
    assert!(note.as_ref().is_err_and(|why| why.contains("not saved") && !why.contains("secret")), "{note:?}");
    assert!(a.settings.is_dirty() && a.config == expected);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saved_settings_apply_at_once() {
    use DownloadStatus::{Downloading, Pending};
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    bring(&mut a, 1..13, 2, false);
    open(&mut a, &["Book 1", "Book 2"]);
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Download);
    assert_eq!(statuses(&a), [Downloading, Pending]);
    assert!(a.vine.is_none() && !a.can_rsync());

    act(&mut a, Action::Show(View::Settings));
    type_in(&mut a, Field::Concurrent, "2");
    type_in(&mut a, Field::VineKey, "one");
    edit(&mut a, Edit::Set(|c| c.comicvine_enabled = true));
    edit(&mut a, Edit::Set(|c| c.view = ViewMode::List));
    edit(&mut a, Edit::Set(|c| c.convert_cbr = true));
    type_in(&mut a, Field::Destination, "nas:/comics");
    edit(&mut a, Edit::Save);
    assert_eq!(statuses(&a), [Downloading, Downloading]);
    assert_eq!(a.vine.as_ref().unwrap().key, "one");
    assert_eq!((a.browse.view, a.view), (ViewMode::List, View::Settings));
    assert!(a.can_rsync());
    // Queued before, so with the settings of then
    assert!(!a.downloads[1].options.config.convert_cbr);
    assert!(a.options_for("", a.config.output_dir.clone(), None).config.convert_cbr);

    // A view and filters picked for the session outlast other changes
    act(&mut a, Action::ViewAs(ViewMode::Grid));
    act(&mut a, Action::Filter(0, "2001".into()));
    type_in(&mut a, Field::VineKey, "two");
    type_in(&mut a, Field::Destination, "");
    let feed = a.browse.loading.is_some();
    edit(&mut a, Edit::Save);
    assert_eq!(a.vine.as_ref().unwrap().key, "two");
    assert_eq!((a.browse.view, a.browse.typed[0].as_str(), a.browse.loading.is_some()), (ViewMode::Grid, "2001", feed));
    assert!(!a.can_rsync());
    // New filters fetch anew, without leaving the settings
    type_in(&mut a, Field::Year, "2015");
    edit(&mut a, Edit::Set(|c| c.comicvine_enabled = false));
    edit(&mut a, Edit::Save);
    assert_eq!((a.browse.typed[0].as_str(), a.browse.loading.is_some(), a.view), ("2015", true, View::Settings));
    assert!(a.vine.is_none());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_new_komga_replaces_the_badges_of_the_old() {
    let dir = temp_dir();
    let mut a = app(
        &dir,
        AppConfig { komga_url: Some("http://127.0.0.1:1".into()), komga_api_key: Some("old".into()), ..AppConfig::default() },
    );
    let old = a.last_id;
    let owned = |a: &App| a.owned("Saga #60 (2022)", "").is_some();
    let _ = a.update(Message::Komga { id: old, result: Err("Komga refused the API key".into()) });
    assert!(a.komga_note.is_some());

    let (url, _) = crate::komga::tests::mock("200 OK").await;
    type_in(&mut a, Field::KomgaUrl, &url);
    type_in(&mut a, Field::KomgaKey, "new");
    edit(&mut a, Edit::Save);
    assert!(a.komga_note.is_none());
    let library = async |a: &App| {
        let (url, key) = a.config.komga().unwrap();
        crate::komga::fetch(&url, &key).await
    };
    // The old server answers late
    let _ = a.update(Message::Komga { id: old, result: library(&a).await });
    assert!(!owned(&a));
    let _ = a.update(Message::Komga { id: a.last_id, result: library(&a).await });
    assert!(owned(&a));
    // Other settings leave them alone, and without a server they go
    type_in(&mut a, Field::Quality, "80");
    edit(&mut a, Edit::Save);
    assert!(owned(&a));
    type_in(&mut a, Field::KomgaUrl, "");
    edit(&mut a, Edit::Save);
    assert!(!owned(&a));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

/// An app with one download that runs
fn downloading(dir: &Path, config: AppConfig) -> App {
    let mut a = app(dir, config);
    show(&mut a, 1, 2, true);
    open(&mut a, &["Saga"]);
    act(&mut a, Action::Download);
    a
}

fn press(a: &mut App, modifiers: Modifiers, key: Key) {
    if let Some(message) = pressed(modifiers, key, event::Status::Ignored, false) {
        let _ = a.update(message);
        look_at_folders(a);
    }
}

fn pressed(modifiers: Modifiers, key: Key, status: event::Status, repeat: bool) -> Option<Message> {
    let event = keyboard::Event::KeyPressed {
        modified_key: key.clone(),
        key,
        physical_key: key::Physical::Unidentified(key::NativeCode::Unidentified),
        location: Location::Standard,
        modifiers,
        text: None,
        repeat,
    };
    keys::on_event(iced::Event::Keyboard(event), status, window::Id::unique())
}

fn letter(c: &str) -> Key {
    Key::Character(c.into())
}

const ESCAPE: Key = Key::Named(key::Named::Escape);
const ENTER: Key = Key::Named(key::Named::Enter);

#[tokio::test]
async fn quitting_asks_only_while_something_runs() {
    for (confirm, busy) in [(true, true), (true, false), (false, true), (false, false)] {
        let requests: [fn(&mut App); 3] = [
            |a| press(a, Modifiers::COMMAND, letter("Q")),
            |a| press(a, Modifiers::ALT, Key::Named(key::Named::F4)),
            |a| drop(a.update(Message::RequestQuit)),
        ];
        for request in requests {
            let dir = temp_dir();
            let config = AppConfig { confirm_close_active: confirm, ..AppConfig::default() };
            let mut a = if busy { downloading(&dir, config) } else { app(&dir, config) };
            request(&mut a);
            let asked = confirm && busy;
            assert_eq!((a.quitting, a.closing), (asked.then_some(false), !asked), "{confirm} {busy}");
            drop(a);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[test]
fn a_sync_is_asked_about_until_it_ends() {
    let dir = temp_dir();
    let mut a =
        downloading(&dir, AppConfig { rsync_destination: "/nowhere".into(), rsync_auto_sync: true, ..AppConfig::default() });
    let id = a.downloads[0].id;
    let _ = a.update(Message::RequestQuit);
    // From the download on to its sync
    let _ = a.update(Message::Download { id, event: saved(&dir) });
    assert!(a.active.is_empty() && a.syncing.is_some() && a.quitting.is_some());
    let _ = a.update(Message::Synced { id, result: Ok(()) });
    assert_eq!((a.quitting, a.closing), (None, false));
    // Clicked just as the question went away
    act(&mut a, Action::CloseAnyway);
    assert!(a.closing && a.config.confirm_close_active);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn not_asking_again_is_saved_only_when_closing() {
    let dir = temp_dir();
    let path = dir.join("config.toml");
    let mut a = downloading(&dir, AppConfig::default());
    // Not saved, so it must not get into the file
    type_in(&mut a, Field::Quality, "71");
    for keep in [|a: &mut App| act(a, Action::KeepOpen), |a: &mut App| press(a, Modifiers::empty(), ESCAPE)] {
        let _ = a.update(Message::RequestQuit);
        assert_eq!(a.quitting, Some(false), "unticked each time");
        act(&mut a, Action::DontAskAgain(true));
        // Asking for it twice does not lose the tick
        let _ = a.update(Message::RequestQuit);
        assert_eq!(a.quitting, Some(true));
        keep(&mut a);
        assert!(a.quitting.is_none() && !a.closing && a.config.confirm_close_active && !path.exists());
        assert_eq!(statuses(&a), [DownloadStatus::Downloading]);
    }
    let _ = a.update(Message::RequestQuit);
    act(&mut a, Action::DontAskAgain(true));
    act(&mut a, Action::CloseAnyway);
    assert!(a.closing);
    let written = config::load(&path).unwrap().unwrap();
    assert_eq!((written.confirm_close_active, written.optimize_quality), (false, 85));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();

    // Without a tick nothing is written, and a file that cannot be written does not matter
    for tick in [false, true] {
        let dir = temp_dir();
        let mut a = downloading(&dir, AppConfig::default());
        if tick {
            a.config_path = Some(dir.clone());
        }
        let _ = a.update(Message::RequestQuit);
        act(&mut a, Action::DontAskAgain(tick));
        act(&mut a, Action::CloseAnyway);
        assert!(a.closing && !dir.join("config.toml").exists());
        drop(a);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn keys_are_read_as_shortcuts() {
    use event::Status::{Captured, Ignored};
    let read = |modifiers, key, status, repeat| match pressed(modifiers, key, status, repeat) {
        Some(Message::Shortcut(shortcut)) => Some(shortcut),
        _ => None,
    };
    for (key, shortcut) in [
        ("q", Shortcut::Quit),
        ("1", Shortcut::Show(View::Browse)),
        ("2", Shortcut::Show(View::Downloads)),
        ("3", Shortcut::Show(View::Settings)),
        (",", Shortcut::Show(View::Settings)),
        ("l", Shortcut::FindComics),
        ("r", Shortcut::Refresh),
        ("s", Shortcut::SaveSettings),
    ] {
        // Also while a text input has the focus, but once per press
        assert_eq!(read(Modifiers::COMMAND, letter(key), Captured, false), Some(shortcut));
        assert_eq!(read(Modifiers::COMMAND, letter(key), Ignored, true), None);
        assert_eq!(read(Modifiers::empty(), letter(key), Ignored, false), None);
    }
    // Those of the text inputs
    for key in ["a", "c", "v", "x"] {
        assert_eq!(read(Modifiers::COMMAND, letter(key), Captured, false), None);
    }
    let named = |modifiers, name, repeat| read(modifiers, Key::Named(name), Ignored, repeat);
    assert_eq!(named(Modifiers::ALT, key::Named::F4, false), Some(Shortcut::Quit));
    assert_eq!(named(Modifiers::empty(), key::Named::F4, false), None);
    assert_eq!(named(Modifiers::empty(), key::Named::F5, false), Some(Shortcut::Refresh));
    assert_eq!(named(Modifiers::empty(), key::Named::Tab, true), Some(Shortcut::NextInput));
    assert_eq!(named(Modifiers::SHIFT, key::Named::Tab, false), Some(Shortcut::PreviousInput));
    for modifiers in [Modifiers::ALT, Modifiers::ALT | Modifiers::SHIFT] {
        assert_eq!(named(modifiers, key::Named::Tab, false), None);
    }
    // Those of a text input too, if it has the focus
    for status in [Captured, Ignored] {
        let free = status == Ignored;
        let enter = read(Modifiers::empty(), ENTER, status, false);
        assert_eq!(enter, free.then_some(Shortcut::OpenSelected));
        let all = read(Modifiers::COMMAND, letter("a"), status, false);
        assert_eq!(all, free.then_some(Shortcut::SelectAll));
    }
    for modifiers in [Modifiers::empty(), Modifiers::COMMAND | Modifiers::ALT, Modifiers::COMMAND | Modifiers::SHIFT] {
        assert_eq!(read(modifiers, letter("a"), Ignored, false), None);
    }
    // It leaves the text input first
    assert_eq!(read(Modifiers::empty(), ESCAPE, Captured, false), None);
    let space = |status| read(Modifiers::empty(), Key::Named(key::Named::Space), status, false);
    assert_eq!((space(Ignored), space(Captured)), (Some(Shortcut::TogglePause), None));
}

#[test]
fn shortcuts_follow_what_is_on_screen() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    show(&mut a, 1, 2, true);
    let ctrl = |a: &mut App, key: &str| press(a, Modifiers::COMMAND, letter(key));
    for (key, view) in
        [("2", View::Downloads), ("3", View::Settings), ("1", View::Browse), (",", View::Settings), ("l", View::Browse)]
    {
        ctrl(&mut a, key);
        assert_eq!(a.view, view);
    }
    // Refresh keeps the feed, and is for Browse only
    act(&mut a, Action::Feed(FeedSource::Marvel));
    show(&mut a, 1, 2, true);
    ctrl(&mut a, "2");
    ctrl(&mut a, "r");
    assert!(a.browse.loading.is_none() && a.view == View::Downloads);
    ctrl(&mut a, "1");
    open(&mut a, &["Saga"]);
    // Beside the results, a comic covers nothing
    ctrl(&mut a, "l");
    assert!(a.detail.is_some() && a.dialog().is_none());
    press(&mut a, Modifiers::empty(), Key::Named(key::Named::F5));
    assert!(a.browse.loading.is_some() && a.detail.is_some());
    show(&mut a, 1, 2, true);
    // Another view is not left covered
    ctrl(&mut a, "2");
    assert!(a.detail.is_none());
    act(&mut a, Action::Open(0));
    assert!(a.dialog().is_some());
    ctrl(&mut a, "l");
    assert!(a.detail.is_none());

    // Only valid changes are saved, and only from the settings
    let path = dir.join("config.toml");
    type_in(&mut a, Field::Quality, "71");
    ctrl(&mut a, "s");
    assert!(!path.exists());
    ctrl(&mut a, "3");
    type_in(&mut a, Field::Quality, "7");
    ctrl(&mut a, "s");
    assert!(!path.exists());
    type_in(&mut a, Field::Quality, "71");
    ctrl(&mut a, "s");
    assert_eq!(config::load(&path).unwrap().unwrap().optimize_quality, 71);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn escape_closes_the_topmost_first() {
    let dir = temp_dir();
    std::fs::write(dir.join("a.cbz"), zip_of(&[("1.png", &page(4, 6, ImageFormat::Png))])).unwrap();
    let mut a = downloading(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    let done = a.downloads[0].id;
    let _ = a.update(Message::Download { id: done, event: saved(&dir) });
    open(&mut a, &["Saga"]);
    act(&mut a, Action::Download);
    act(&mut a, Action::Show(View::Settings));
    edit(&mut a, Edit::AskClear(Target::One(Item::Settings)));
    act(&mut a, Action::Open(0));
    act(&mut a, Action::Peek(done));
    let _ = a.update(Message::RequestQuit);
    let up = |a: &App| [a.quitting.is_some(), a.peek.is_some(), a.detail.is_some(), a.storage.asking.is_some()];
    assert_eq!(up(&a), [true; 4]);
    // The question is answered before anything else happens
    press(&mut a, Modifiers::COMMAND, letter("1"));
    assert_eq!((up(&a), a.view), ([true; 4], View::Settings));
    for closed in 1..=4 {
        press(&mut a, Modifiers::empty(), ESCAPE);
        assert_eq!(up(&a), [0, 1, 2, 3].map(|n| n >= closed));
    }
    assert!(!a.closing);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn not_asking_again_spares_a_broken_config() {
    // There is no file on a new install
    let broken = "output_dir = \"/mnt/comics\"\nauto_unzip = 3\n";
    let edited = "output_dir = \"/mnt/comics\"\n";
    for before in [None, Some(broken), Some(edited)] {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        if let Some(before) = before {
            std::fs::write(&path, before).unwrap();
        }
        let mut a = downloading(&dir, AppConfig::default());
        let _ = a.update(Message::RequestQuit);
        act(&mut a, Action::DontAskAgain(true));
        act(&mut a, Action::CloseAnyway);
        assert!(a.closing);
        match before {
            Some(before) if before == broken => assert_eq!(std::fs::read_to_string(&path).unwrap(), before),
            _ => {
                let written = config::load(&path).unwrap().unwrap();
                assert!(!written.confirm_close_active);
                // Edited by hand since the start
                assert_eq!(written.output_dir == "/mnt/comics", before.is_some());
            }
        }
        let kept = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|f| f.file_name().to_string_lossy().starts_with("config.") && f.path() != path);
        assert!(!kept, "nothing was replaced");
        drop(a);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_retry_leaves_the_comic_that_was_kept() {
    let dir = temp_dir();
    let mut a = downloading(&dir, AppConfig::default());
    let id = a.downloads[0].id;
    // By an earlier version, and with the name taken that it gets now
    let stage = dir.join("stage");
    for name in ["baxter-1-7", "kept-1-7"] {
        std::fs::create_dir_all(stage.join(name)).unwrap();
        std::fs::write(stage.join(name).join("a.cbz"), name).unwrap();
    }
    let why = anyhow::anyhow!("Kept {}: full", stage.join("baxter-1-7/a.cbz").display());
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Err(why)) });
    act(&mut a, Action::Retry(id));
    assert_eq!(statuses(&a), [DownloadStatus::Downloading]);
    assert_eq!(std::fs::read(stage.join("kept-1-7-2/a.cbz")).unwrap(), b"baxter-1-7");
    assert!(!stage.join("baxter-1-7").exists() && stage.join("kept-1-7/a.cbz").is_file());

    // Not while the drive is away that it is on, but if only the comic is gone
    for (gone, status) in
        [("away/baxter-1-8/a.cbz", DownloadStatus::Failed), ("stage/baxter-1-8/a.cbz", DownloadStatus::Downloading)]
    {
        let why = anyhow::anyhow!("Kept {}: full", dir.join(gone).display());
        let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Err(why)) });
        act(&mut a, Action::Retry(id));
        assert_eq!((statuses(&a), a.error.is_some()), (vec![status.clone()], status == DownloadStatus::Failed));
        a.error = None;
    }

    // One that only the history tells of is not forgotten before it was dismissed
    let why = anyhow::anyhow!("Kept {}: full", stage.join("kept-1-7/a.cbz").display());
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Err(why)) });
    clear_item(&mut a, Item::History);
    assert_eq!(a.history.entries.len(), 1);
    act(&mut a, Action::Dismiss(id));
    clear_item(&mut a, Item::History);
    assert!(a.history.entries.is_empty() && stage.join("kept-1-7/a.cbz").is_file());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_late_look_at_the_files_does_not_bring_back_what_changed() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 3, ..AppConfig::default() });
    // The start looked already, at nothing, and again once the earlier downloads were known
    for _ in 0..2 {
        assert!(a.looking);
        let _ = a.update(Message::Peekable([].into()));
    }
    assert!(!a.looking);
    show(&mut a, 1, 2, true);
    open(&mut a, &["1", "2", "3"]);
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Download);
    let ids: Vec<u64> = a.downloads.iter().map(|t| t.id).collect();
    for id in &ids[..2] {
        let _ = a.update(Message::Download { id: *id, event: saved(&dir) });
    }
    // Only one look at once, but it is known that there is more to look at
    assert!(a.looking && a.files_changed);
    act(&mut a, Action::Dismiss(ids[0]));
    let _ = a.update(Message::Peekable(ids.iter().copied().collect()));
    assert_eq!(a.peekable, [ids[1]].into(), "neither one that is gone nor one that is not finished");
    assert!(a.looking && !a.files_changed, "looked at anew");
    let _ = a.update(Message::Peekable([].into()));
    assert!(a.peekable.is_empty() && !a.looking);

    // The viewer ignores an answer for one that was closed
    act(&mut a, Action::Peek(ids[1]));
    let late = a.last_id;
    act(&mut a, Action::ClosePeek);
    act(&mut a, Action::Peek(ids[1]));
    let _ = a.update(Message::PeekFound { id: late, result: Ok(vec![dir.join("a.cbz")]) });
    assert!(a.peek.as_ref().is_some_and(|v| v.files.is_empty() && matches!(v.book, Book::Opening)));
    let _ = a.update(Message::PeekFound { id: a.last_id, result: Err(anyhow::anyhow!("gone")) });
    assert!(matches!(&a.peek.as_ref().unwrap().book, Book::Failed(why) if why == "gone"));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn komga_is_asked_once_after_the_last_sync_if_any_worked() {
    let (good, bad) = (|| Ok(()), || Err("full".to_string()));
    for (results, asked) in [
        (vec![good(), bad()], [false, true]),
        (vec![bad(), good()], [false, true]),
        (vec![good(), good()], [false, true]),
        (vec![bad(), bad()], [false, false]),
    ] {
        let dir = temp_dir();
        let config = AppConfig {
            rsync_destination: "/nowhere".into(),
            komga_url: Some("http://127.0.0.1:1".into()),
            komga_api_key: Some("key".into()),
            ..AppConfig::default()
        };
        let mut a = app(&dir, config);
        show(&mut a, 1, 2, true);
        open(&mut a, &["1", "2"]);
        act(&mut a, Action::TickAll);
        act(&mut a, Action::Download);
        let ids: Vec<u64> = a.downloads.iter().map(|t| t.id).collect();
        for id in &ids {
            let _ = a.update(Message::Download { id: *id, event: saved(&dir) });
        }
        act(&mut a, Action::Sync);
        for ((id, result), asked) in ids.iter().zip(results).zip(asked) {
            let before = a.komga_request;
            let _ = a.update(Message::Synced { id: *id, result });
            assert_eq!(a.komga_request != before, asked);
        }
        drop(a);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// The user takes longer to answer than for a double click
fn ask(a: &mut App, target: Target) {
    edit(a, Edit::AskClear(target));
    let (asked, at) = a.storage.asking.as_mut().unwrap();
    assert_eq!(*asked, target);
    *at -= Duration::from_secs(1);
}

/// Click "Clear" and confirm
fn clear_item(a: &mut App, item: Item) {
    ask(a, Target::One(item));
    edit(a, Edit::Clear(Target::One(item)));
    assert_eq!(a.storage.asking, None);
}

#[test]
fn clearing_the_history_spares_what_goes_on() {
    let dir = temp_dir();
    let comic = dir.join("a.cbz");
    std::fs::write(&comic, "comic").unwrap();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 2, ..AppConfig::default() });
    show(&mut a, 1, 2, true);
    let books = ["done", "failed", "partial", "syncs", "stuck", "cancelled", "runs", "waits"];
    open(&mut a, &books);
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Download);
    let ids: Vec<u64> = a.downloads.iter().map(|t| t.id).collect();
    let end = |a: &mut App, n: usize, event| drop(a.update(Message::Download { id: ids[n], event }));
    let fail = |why: &str| DownloadEvent::Finished(Err(anyhow::anyhow!("{why}")));
    end(&mut a, 0, saved(&dir));
    end(&mut a, 1, fail("gone"));
    let part = dir.join("stage/baxter-1-0/a.part");
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "123").unwrap();
    end(&mut a, 2, DownloadEvent::Started { resume: Resume { part: part.clone(), url: "u".into(), total: 9 }, offset: 3 });
    end(&mut a, 2, fail("offline"));
    end(&mut a, 3, saved(&dir));
    a.downloads[3].sync = SyncState::Queued;
    end(&mut a, 4, fail("Kept /stage/baxter-1-7/Saga: full"));
    // Its task has not stopped yet
    act(&mut a, Action::Cancel(ids[5]));

    // Nothing goes without the question, or for another answer
    let left = |a: &App| a.downloads.iter().map(|t| t.title.clone()).collect::<Vec<_>>();
    act(&mut a, Action::Show(View::Settings));
    edit(&mut a, Edit::Clear(Target::One(Item::History)));
    ask(&mut a, Target::One(Item::Covers));
    edit(&mut a, Edit::Clear(Target::One(Item::History)));
    ask(&mut a, Target::One(Item::History));
    press(&mut a, Modifiers::empty(), Key::Named(key::Named::Escape));
    assert_eq!((left(&a).len(), a.storage.asking), (books.len(), None));
    ask(&mut a, Target::One(Item::History));
    act(&mut a, Action::Show(View::Settings));
    assert_eq!(a.storage.asking, None);

    clear_item(&mut a, Item::History);
    let stay = ["partial", "syncs", "stuck", "cancelled", "runs", "waits"];
    assert_eq!(left(&a), stay);
    assert!(a.settings.note.as_ref().is_some_and(|(_, note)| note.is_ok()));
    assert!(a.active.len() == 2 && part.is_file() && comic.is_file());
    drop(a);
    let (history, _) = History::load(dir.join("history.json"));
    assert_eq!(history.entries.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(), stay);
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn clearing_all_spares_the_settings_and_what_is_needed() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 2, ..AppConfig::default() });
    show(&mut a, 1, 2, true);
    let books = ["done", "failed", "partial", "syncs", "stuck", "runs", "waits", "more"];
    open(&mut a, &books);
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Download);
    let write = |file: &str| {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "123").unwrap();
        path
    };
    let measure = |a: &mut App, item, count| {
        let id = a.last_id + 1;
        let _ = a.measure_storage();
        // Each look has an id of its own, in the order of the items
        for id in id..=a.last_id {
            let _ = a.update(Message::Measured { item, id, usage: Usage { count, bytes: 3 } });
        }
    };
    let (covers, vine) = (dir.join("covers"), dir.join("vine"));
    a.covers.use_disk(DiskCache { dir: covers.clone(), extension: "img" }, 1000);
    a.comicvine.cache = Some(DiskCache { dir: vine.clone(), extension: "json" });

    // There is nothing yet, or it is not known; the settings do not count
    assert!(!a.any_stored());
    let _ = a.measure_storage();
    assert!(!a.any_stored());
    measure(&mut a, Item::Covers, 0);
    assert!(!a.any_stored());
    assert!(a.stored(Item::Settings).0);
    measure(&mut a, Item::Covers, 1);
    assert!(a.any_stored());

    let ids: Vec<u64> = a.downloads.iter().map(|t| t.id).collect();
    let end = |a: &mut App, n: usize, event| drop(a.update(Message::Download { id: ids[n], event }));
    let fail = |why: String| DownloadEvent::Finished(Err(anyhow::anyhow!(why)));
    end(&mut a, 0, saved(&dir));
    end(&mut a, 1, fail("gone".into()));
    let part = write("stage/baxter-1-0/a.part");
    end(&mut a, 2, DownloadEvent::Started { resume: Resume { part: part.clone(), url: "u".into(), total: 9 }, offset: 3 });
    end(&mut a, 2, fail("offline".into()));
    end(&mut a, 3, saved(&dir));
    a.downloads[3].sync = SyncState::Syncing;
    let stuck = write("stage/baxter-1-7/Saga/b.cbz");
    end(&mut a, 4, fail(format!("Kept {}: full", stuck.display())));

    let own = format!("stage/baxter-{}-999999/c.part", std::process::id());
    let output = into_dir(&dir).config.output_dir;
    let comic = Path::new(&output).join("Saga/d.cbz");
    std::fs::create_dir_all(comic.parent().unwrap()).unwrap();
    std::fs::write(&comic, "123").unwrap();
    let settings = write("config.toml");
    let stay = [part, stuck, comic, settings, write(&own), write("stage/kept-1-5/Saga/e.cbz")];
    let go = ["covers/a.img", "vine/a.json", "stage/baxter-1-9/f.part", "config.backup-1.toml", "history.corrupt-2.json"];
    let go = go.map(write);
    let remember = |a: &App| drop(a.comicvine.answers.lock().unwrap().insert("url".into(), Default::default()));
    remember(&a);

    // Neither a double click nor the answer to another question clears anything
    let titles = |a: &App| a.downloads.iter().map(|t| t.title.clone()).collect::<Vec<_>>();
    act(&mut a, Action::Show(View::Settings));
    edit(&mut a, Edit::AskClear(Target::All));
    edit(&mut a, Edit::Clear(Target::All));
    assert!(a.storage.asking.is_some_and(|(target, _)| target == Target::All));
    ask(&mut a, Target::One(Item::Covers));
    edit(&mut a, Edit::Clear(Target::All));
    assert_eq!((titles(&a).len(), a.storage.asking), (books.len(), None));
    ask(&mut a, Target::All);
    press(&mut a, Modifiers::empty(), Key::Named(key::Named::Escape));
    assert_eq!(a.storage.asking, None);
    ask(&mut a, Target::All);
    act(&mut a, Action::Show(View::Downloads));
    assert_eq!(a.storage.asking, None);
    assert!(go.iter().all(|path| path.is_file()));

    // What the confirmed click does before the background goes on
    let config = a.config.clone();
    let sweep = a.sweep();
    let left = ["partial", "syncs", "stuck", "runs", "waits", "more"];
    assert_eq!(titles(&a), left);
    assert!(a.comicvine.answers.lock().unwrap().is_empty());
    assert!(!a.any_stored(), "not to be cleared twice at once");
    assert_eq!(sweep.stores[0].0, Item::Backups, "before a save can make a new one");
    let result = sweep.run();
    assert_eq!(result, Ok(15));
    let _ = a.update(Message::ClearedAll(result));
    assert_eq!(a.settings.note.as_ref().unwrap().1.as_deref(), Ok("Storage cleared, 15 B deleted"));
    assert!(go.iter().all(|path| !path.exists()));
    for path in &stay {
        assert_eq!(std::fs::read(path).unwrap(), b"123", "{}", path.display());
    }
    assert!(a.config == config && a.active.len() == 2);

    // The button does the same
    remember(&a);
    ask(&mut a, Target::All);
    edit(&mut a, Edit::Clear(Target::All));
    assert!(a.storage.asking.is_none() && a.comicvine.answers.lock().unwrap().is_empty());
    drop(a);
    let (history, _) = History::load(dir.join("history.json"));
    assert_eq!(history.entries.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(), left);
    drop(history);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_cannot_be_cleared_is_said_and_does_not_keep_the_rest() {
    let dir = temp_dir();
    let mut a = downloading(&dir, AppConfig::default());
    let id = a.downloads[0].id;
    let _ = a.update(Message::Download { id, event: saved(&dir) });
    let (history, backup) = (dir.join("history.json"), dir.join("config.backup-1.toml"));
    std::fs::write(&backup, "123").unwrap();
    // It cannot be written to
    std::fs::remove_file(&history).unwrap();
    std::fs::create_dir_all(history.join("in the way")).unwrap();
    let result = a.sweep().run();
    assert!(result.as_ref().is_err_and(|why| why.starts_with("Download history not cleared: ")), "{result:?}");
    assert_eq!((a.downloads.len(), a.history.entries.len(), backup.exists()), (1, 1, false));
    let _ = a.update(Message::ClearedAll(result));
    assert!(a.settings.note.as_ref().is_some_and(|(_, note)| note.is_err()));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_reset_of_the_settings_is_written_at_once() {
    let dir = temp_dir();
    let path = dir.join("config.toml");
    let mut a = app(&dir, config::tests::changed());
    type_in(&mut a, Field::Quality, "7");
    // Neither Esc nor another tab leaves the question, or resets anything
    ask(&mut a, Target::One(Item::Settings));
    press(&mut a, Modifiers::empty(), ESCAPE);
    assert_eq!(a.storage.asking, None);
    ask(&mut a, Target::One(Item::Settings));
    act(&mut a, Action::Show(View::Browse));
    act(&mut a, Action::Show(View::Settings));
    assert_eq!(a.storage.asking, None);
    ask(&mut a, Target::One(Item::Settings));
    assert!(!path.exists() && a.settings.is_dirty());
    edit(&mut a, Edit::Clear(Target::One(Item::Settings)));
    assert_eq!(config::load(&path).unwrap(), Some(AppConfig::default()));
    assert!(a.config == AppConfig::default() && !a.settings.is_dirty() && a.settings.errors.is_empty());
    assert!(a.vine.is_none() && a.config.komga().is_none());
    assert_eq!(a.settings.note.as_ref().unwrap().1.as_deref(), Ok("Settings reset"));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_size_of_the_history_is_shown_once_it_is_known() {
    let dir = temp_dir();
    let mut a = downloading(&dir, AppConfig::default());
    let id = a.downloads[0].id;
    let _ = a.update(Message::Download { id, event: saved(&dir) });
    let measured = |a: &mut App| {
        assert_eq!(a.stored(Item::History).1.split(", ").last(), Some("Calculating…"));
        let _ = a.update(Message::Measured { item: Item::History, id: a.last_id, usage: Usage { count: 1, bytes: 7 } });
        a.stored(Item::History)
    };
    let _ = a.measure(Item::History);
    assert_eq!(measured(&mut a), (true, "1 ended, 7 B".into()));
    // It is another size once some are forgotten
    clear_item(&mut a, Item::History);
    assert_eq!(measured(&mut a), (false, "Empty, 7 B".into()));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_the_last_look_at_what_is_stored_counts() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    act(&mut a, Action::Show(View::Settings));
    let (id, usage) = (a.last_id, |count| Usage { count, bytes: 1 });
    act(&mut a, Action::Show(View::Settings));
    let item = Item::Backups;
    let _ = a.update(Message::Measured { item, id: id - 1, usage: usage(1) });
    assert_eq!(a.stored(item), (false, "Calculating…".into()));
    let _ = a.update(Message::Measured { item, id: a.last_id, usage: usage(2) });
    assert_eq!(a.stored(item), (true, "2 files, 1 B".into()));
    // Looked at anew, and until then not to be cleared again
    clear_item(&mut a, item);
    assert_eq!(a.stored(item), (false, "Calculating…".into()));
    let _ = a.update(Message::Cleared { item, result: Err("cannot delete x".into()) });
    assert!(a.settings.note.as_ref().is_some_and(|(_, note)| note.is_err()));
    let _ = a.update(Message::Measured { item, id: a.last_id, usage: Usage::default() });
    // The note took an id too, before the look
    assert_eq!(a.stored(item), (false, "Empty".into()));
    // Without a cache on disk there is nothing to look at
    assert_eq!(a.stored(Item::Covers), (false, "Empty".into()));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_comic_is_queued_from_its_card_only_once() {
    use DownloadStatus::{Cancelled, Choosing, Completed, Downloading, Pending};
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    bring(&mut a, 0..2, 2, true);
    for index in [0, 0, 1, 1, 9] {
        queue(&mut a, &[index]);
    }
    assert_eq!((statuses(&a), a.detail.is_none()), (vec![Downloading, Pending], true));
    assert_eq!(a.downloads[1].url, comic(1).page_url);

    // Nor from its own page
    open(&mut a, &["Saga"]);
    act(&mut a, Action::Download);
    assert_eq!((a.downloads.len(), a.detail.is_some()), (2, true));
    act(&mut a, Action::CloseDetail);

    // Several books are asked about, and the choice may be made from the results too
    let id = a.downloads[0].id;
    let groups = vec![group("Book 1"), group("Book 2")];
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Ok(Outcome::Choose(groups))) });
    queue(&mut a, &[0]);
    assert_eq!(statuses(&a), [Choosing, Downloading]);
    open(&mut a, &["Book 1", "Book 2"]);
    act(&mut a, Action::Tick(1));
    act(&mut a, Action::Download);
    let books: Vec<_> = a.downloads.iter().map(|t| (t.id == id, t.options.book.as_deref())).collect();
    assert_eq!(books, [(false, None), (true, Some("Book 2"))]);

    // Once it is over, it can be downloaded again
    let other = a.downloads[0].id;
    let _ = a.update(Message::Download { id: other, event: saved(&dir) });
    act(&mut a, Action::Cancel(id));
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Ok(Outcome::Cancelled)) });
    queue(&mut a, &[1]);
    assert_eq!(statuses(&a), [Completed, Cancelled, Downloading]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn other_books_of_a_page_can_be_queued_beside_the_first() {
    use DownloadStatus::{Downloading, Failed, Pending};
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    show(&mut a, 1, 2, true);
    open(&mut a, &["Book 1", "Book 2"]);
    act(&mut a, Action::Tick(0));
    act(&mut a, Action::Download);
    // All are ticked, but the first is on its way
    open(&mut a, &["Book 1", "Book 2"]);
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Download);
    let books = |a: &App| a.downloads.iter().map(|t| t.options.book.clone().unwrap()).collect::<Vec<_>>();
    assert_eq!((books(&a), statuses(&a)), (vec!["Book 1".into(), "Book 2".into()], vec![Downloading, Pending]));
    open(&mut a, &["Book 1", "Book 2"]);
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Download);
    assert_eq!((a.downloads.len(), a.detail.is_some()), (2, true));
    act(&mut a, Action::CloseDetail);

    // A retry is no way around it
    let id = a.downloads[0].id;
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Err(anyhow::anyhow!("offline"))) });
    open(&mut a, &["Book 1", "Book 2"]);
    act(&mut a, Action::Tick(0));
    act(&mut a, Action::Download);
    act(&mut a, Action::Retry(id));
    assert_eq!((books(&a).len(), statuses(&a)), (3, vec![Failed, Downloading, Pending]));
    assert!(a.error.unwrap().contains("another download"));
    drop(a.history);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_cannot_be_opened_is_said() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    let _ = a.update(Message::Opened(Ok(())));
    assert_eq!(a.error, None);
    let _ = a.update(Message::Opened(Err("no longer here".into())));
    assert_eq!(a.error.as_deref(), Some("no longer here"));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Run the only active download, which nothing does here otherwise
fn run_active(a: &mut App) -> Pin<Box<dyn Stream<Item = DownloadEvent>>> {
    let (cancel, stopped) = oneshot::channel();
    a.active[0].cancel = Some(cancel);
    let task = a.downloads.iter().find(|t| a.active[0].is(t.id)).unwrap();
    Box::pin(events(a.client.clone(), task.url.clone(), task.title.clone(), task.options.clone(), stopped))
}

/// Tell the app of these events until there are no more
async fn drain(a: &mut App, id: u64, mut stream: Pin<Box<dyn Stream<Item = DownloadEvent>>>) {
    while let Some(event) = tokio::time::timeout(Duration::from_secs(10), stream.next()).await.unwrap() {
        let _ = a.update(Message::Download { id, event });
    }
}

const PAGE: &str = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n\
    <a class='aio-red' href='{base}/getcomics.org/dls/x'>Download now</a>";

/// An app with a real download, paused after 4 of its 10 bytes but not stopped yet. It is staged
/// under `stage`, which may be another directory than the next start uses.
async fn pausing(dir: &Path, stage: &str) -> (App, u64, Pin<Box<dyn Stream<Item = DownloadEvent>>>) {
    let half = "HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=\"Saga.pdf\"\r\nContent-Length: 10\r\n\r\n0123";
    let file = "/getcomics.org/dls/x";
    let (url, _) = serve_routes(&[("/", PAGE), (file, half)], Some(file)).await;
    let mut a = app(dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    a.config.use_local_staging = true;
    a.config.staging_dir = dir.join(stage).to_str().unwrap().into();
    show(&mut a, 1, 2, true);
    a.browse.comics[0].page_url = url;
    queue(&mut a, &[0]);
    let id = a.downloads[0].id;
    let mut stream = run_active(&mut a);
    while a.downloads[0].bytes_downloaded < 4 {
        let event = tokio::time::timeout(Duration::from_secs(10), stream.next()).await.unwrap().unwrap();
        let _ = a.update(Message::Download { id, event });
    }
    act(&mut a, Action::Pause(id));
    assert_eq!((statuses(&a), a.active.len(), a.is_busy()), (vec![DownloadStatus::Paused], 1, false));
    (a, id, stream)
}

fn part_of(a: &App) -> PathBuf {
    a.downloads[0].options.resume.as_ref().unwrap().part.clone()
}

#[tokio::test]
async fn a_paused_download_goes_on_from_its_bytes() {
    // In the same session, after a restart, and after one with another staging directory
    for (restart, stage) in [(false, "stage"), (true, "stage"), (true, "old")] {
        let dir = temp_dir();
        let (mut a, id, stream) = pausing(&dir, stage).await;
        // Not while it still stops
        act(&mut a, Action::Resume(id));
        assert_eq!(statuses(&a), [DownloadStatus::Paused]);
        drain(&mut a, id, stream).await;
        assert!(a.active.is_empty());
        if restart {
            // Twice, as the first start records it anew
            for _ in 0..2 {
                drop(a);
                a = app(&dir, AppConfig::default());
            }
        }
        let part = part_of(&a);
        assert!(part.starts_with(dir.join(stage)));
        assert_eq!(std::fs::read(&part).unwrap(), b"0123");
        let task = &a.downloads[0];
        assert_eq!((task.status.clone(), task.bytes_downloaded, task.total_bytes), (DownloadStatus::Paused, 4, 10));
        assert!(a.active.is_empty() && !a.is_busy() && a.unfinished() == 1);

        let rest = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-9/10\r\nContent-Disposition: attachment; filename=\"Saga.pdf\"\r\nContent-Length: 6\r\n\r\n456789";
        let (url, requests) = serve_routes(&[("/", PAGE), ("/getcomics.org/dls/x", rest)], None).await;
        a.downloads[0].url = url;
        act(&mut a, Action::Resume(id));
        assert_eq!((statuses(&a), a.downloads[0].bytes_downloaded), (vec![DownloadStatus::Downloading], 4));
        let stream = run_active(&mut a);
        drain(&mut a, id, stream).await;
        assert_eq!(statuses(&a), [DownloadStatus::Completed], "{:?}", a.downloads[0].error);
        let comic = &a.downloads[0].saved.as_ref().unwrap().paths[0];
        assert_eq!(std::fs::read(comic).unwrap(), b"0123456789");
        assert!(requests.lock().unwrap()[1].contains("range: bytes=4-"));
        assert!(!part.parent().unwrap().exists());
        drop(a);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn cancelling_a_paused_download_removes_its_partial_file() {
    // While it still stops, once it has, and after a restart with another staging directory
    for (stopped, restart, stage) in [(false, false, "stage"), (true, false, "stage"), (true, true, "old")] {
        let dir = temp_dir();
        let (mut a, id, stream) = pausing(&dir, stage).await;
        let work = part_of(&a).parent().unwrap().to_path_buf();
        let mut stream = Some(stream);
        if stopped {
            drain(&mut a, id, stream.take().unwrap()).await;
            assert!(work.exists());
        }
        if restart {
            drop(a);
            a = app(&dir, AppConfig::default());
        }
        act(&mut a, Action::Cancel(id));
        if let Some(stream) = stream {
            drain(&mut a, id, stream).await;
        }
        assert_eq!(statuses(&a), [DownloadStatus::Cancelled]);
        assert!(!work.exists() && a.active.is_empty(), "{stopped} {restart}");
        drop(a);
        let (history, _) = History::load(dir.join("history.json"));
        assert_eq!((history.entries[0].state, history.entries[0].paused), (State::Cancelled, false));
        drop(history);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn quitting_while_a_paused_download_stops_leaves_it_paused() {
    let dir = temp_dir();
    let (mut a, id, stream) = pausing(&dir, "stage").await;
    let _ = a.update(Message::RequestQuit);
    // It is nothing to ask about
    assert!(a.closing && a.quitting.is_none());
    drain(&mut a, id, stream).await;
    drop(a);
    let a = app(&dir, AppConfig::default());
    assert_eq!((statuses(&a), a.downloads[0].bytes_downloaded), (vec![DownloadStatus::Paused], 4));
    assert!(part_of(&a).is_file());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn paused_downloads_are_passed_over_until_resumed() {
    use DownloadStatus::{Completed, Downloading, Paused, Pending};
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    bring(&mut a, 0..4, 2, true);
    (0..4).for_each(|index| queue(&mut a, &[index]));
    let ids: Vec<u64> = a.downloads.iter().map(|t| t.id).collect();
    let stopped = |a: &mut App, n: usize| {
        let _ = a.update(Message::Download { id: ids[n], event: DownloadEvent::Finished(Ok(Outcome::Cancelled)) });
    };
    act(&mut a, Action::Pause(ids[1]));
    let _ = a.update(Message::Download { id: ids[0], event: saved(&dir) });
    assert_eq!(statuses(&a), [Completed, Paused, Downloading, Pending]);

    // The slot is free once the download has stopped, and then nothing takes it
    act(&mut a, Action::PauseAll);
    assert_eq!((statuses(&a), a.active.len()), (vec![Completed, Paused, Paused, Paused], 1));
    stopped(&mut a, 2);
    assert_eq!((statuses(&a), a.active.len()), (vec![Completed, Paused, Paused, Paused], 0));
    act(&mut a, Action::ResumeAll);
    assert_eq!((statuses(&a), a.active.len()), (vec![Completed, Downloading, Pending, Pending], 1));

    // Pausing only the one that runs lets the next one start
    act(&mut a, Action::Pause(ids[1]));
    stopped(&mut a, 1);
    assert_eq!(statuses(&a), [Completed, Paused, Downloading, Pending]);
    drop(a);
    let a = app(&dir, AppConfig { max_concurrent_downloads: 4, ..AppConfig::default() });
    assert_eq!(statuses(&a), [Completed, Paused, Downloading, Downloading]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_download_that_is_all_there_is_not_paused() {
    use DownloadStatus::{Completed, Downloading, Extracting, Paused};
    let dir = temp_dir();
    let mut a = downloading(&dir, AppConfig::default());
    let id = a.downloads[0].id;
    let part = dir.join("stage/baxter-1-0/a.part");
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "123").unwrap();
    let send = |a: &mut App, event| drop(a.update(Message::Download { id, event }));
    let resume = Resume { part: part.clone(), url: "u".into(), total: 9 };
    send(&mut a, DownloadEvent::Started { resume, offset: 3 });
    // Moved to its folder, or processed
    send(&mut a, DownloadEvent::Progress { downloaded: 9, total: 9 });
    act(&mut a, Action::PauseAll);
    assert_eq!(statuses(&a), [Downloading]);
    send(&mut a, DownloadEvent::Extracting { size: 9 });
    act(&mut a, Action::PauseAll);
    act(&mut a, Action::Pause(id));
    assert_eq!(statuses(&a), [Extracting]);
    assert!(!a.downloads[0].options.keep_partial.load(Ordering::Relaxed) && a.active[0].cancel.is_some());

    // What was on its way as it was paused does not count, unless the comic was saved
    a.downloads[0].status = Downloading;
    send(&mut a, DownloadEvent::Progress { downloaded: 3, total: 9 });
    act(&mut a, Action::Pause(id));
    send(&mut a, DownloadEvent::Extracting { size: 9 });
    send(&mut a, DownloadEvent::Mirror { index: 0, state: MirrorState::Trying });
    assert_eq!((statuses(&a), a.downloads[0].bytes_downloaded), (vec![Paused], 0));
    send(&mut a, DownloadEvent::Finished(Ok(Outcome::Cancelled)));
    let task = &a.downloads[0];
    assert_eq!((task.status.clone(), task.bytes_downloaded, task.total_bytes), (Paused, 3, 9));
    assert!(part.is_file());
    send(&mut a, saved(&dir));
    assert_eq!(statuses(&a), [Completed]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A session that has ended, with one paused download and its partial file of 3 bytes
fn paused(dir: &Path) -> PathBuf {
    let mut a = downloading(dir, AppConfig::default());
    let id = a.downloads[0].id;
    let part = dir.join("stage/baxter-1-0/a.part");
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "123").unwrap();
    let resume = Resume { part: part.clone(), url: "u".into(), total: 9 };
    let _ = a.update(Message::Download { id, event: DownloadEvent::Started { resume, offset: 3 } });
    act(&mut a, Action::Pause(id));
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Ok(Outcome::Cancelled)) });
    part
}

#[test]
fn what_is_paused_is_neither_swept_nor_cleared() {
    let dir = temp_dir();
    let part = paused(&dir);
    let orphan = dir.join("stage/baxter-1-9");
    std::fs::create_dir_all(&orphan).unwrap();
    let mut a = app(&dir, AppConfig::default());
    assert!(part.is_file() && !orphan.exists(), "at the start");

    let leftovers = |a: &App| Store::Leftovers(Box::new(a.config.clone()), a.history.whole().unwrap().to_vec());
    std::fs::create_dir_all(&orphan).unwrap();
    assert_eq!(leftovers(&a).clear().map(|gone| gone.count), Ok(1));
    assert!(part.is_file() && !orphan.exists(), "leftover staging folders");
    clear_item(&mut a, Item::History);
    assert_eq!((statuses(&a), a.history.entries.len()), (vec![DownloadStatus::Paused], 1));
    std::fs::create_dir_all(&orphan).unwrap();
    a.sweep().run().unwrap();
    assert!(part.is_file() && !orphan.exists(), "clear all");
    // Nor by what takes ended ones off the list
    act(&mut a, Action::ClearFinished);
    let id = a.downloads[0].id;
    act(&mut a, Action::Dismiss(id));
    assert_eq!((statuses(&a), a.history.entries.len()), (vec![DownloadStatus::Paused], 1));
    drop(a);

    // Its drive is away for a session
    let away = dir.join("away");
    std::fs::rename(dir.join("stage"), &away).unwrap();
    drop(app(&dir, AppConfig::default()));
    let _ = std::fs::remove_dir_all(dir.join("stage"));
    std::fs::rename(&away, dir.join("stage")).unwrap();
    let mut a = app(&dir, AppConfig::default());
    assert!(part.is_file());
    act(&mut a, Action::ResumeAll);
    assert_eq!((statuses(&a), a.downloads[0].bytes_downloaded, part_of(&a)), (vec![DownloadStatus::Downloading], 3, part));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_paused_download_without_its_partial_file_starts_over() {
    // Only the file or its directory too, while baxter runs or not
    for (whole, running) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = temp_dir();
        let part = paused(&dir);
        let work = part.parent().unwrap();
        let delete = || if whole { std::fs::remove_dir_all(work) } else { std::fs::remove_file(&part) };
        if !running {
            delete().unwrap();
        }
        let mut a = app(&dir, AppConfig::default());
        assert_eq!(statuses(&a), [DownloadStatus::Paused]);
        if running {
            delete().unwrap();
        }
        act(&mut a, Action::ResumeAll);
        let task = &a.downloads[0];
        assert_eq!((task.status.clone(), task.error.as_deref()), (DownloadStatus::Downloading, None));
        assert_eq!((task.bytes_downloaded, task.total_bytes, task.options.resume.as_ref()), (0, 0, None));
        drop(a);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_paused_comic_is_not_queued_again() {
    use DownloadStatus::{Failed, Paused};
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    bring(&mut a, 0..1, 2, true);
    let end = |a: &mut App, id, event| drop(a.update(Message::Download { id, event }));
    // An earlier try that failed
    queue(&mut a, &[0]);
    let failed = a.downloads[0].id;
    end(&mut a, failed, DownloadEvent::Finished(Err(anyhow::anyhow!("offline"))));
    queue(&mut a, &[0]);
    let id = a.downloads[1].id;
    act(&mut a, Action::Pause(id));
    end(&mut a, id, DownloadEvent::Finished(Ok(Outcome::Cancelled)));

    queue(&mut a, &[0]);
    open(&mut a, &["Saga"]);
    act(&mut a, Action::Download);
    act(&mut a, Action::CloseDetail);
    act(&mut a, Action::Retry(failed));
    assert_eq!(statuses(&a), [Failed, Paused]);
    act(&mut a, Action::Cancel(id));

    // Of a page with several books, the others can be
    open(&mut a, &["Book 1", "Book 2"]);
    act(&mut a, Action::Tick(0));
    act(&mut a, Action::Download);
    act(&mut a, Action::PauseAll);
    open(&mut a, &["Book 1", "Book 2"]);
    act(&mut a, Action::TickAll);
    act(&mut a, Action::Download);
    let books: Vec<_> = a.downloads[2..].iter().map(|t| t.options.book.as_deref()).collect();
    assert_eq!(books, [Some("Book 1"), Some("Book 2")]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cancelling_what_is_paused_deletes_no_directory_that_is_no_longer_its_own() {
    let dir = temp_dir();
    let part = paused(&dir);
    std::fs::remove_file(&part).unwrap();
    let mut a = app(&dir, AppConfig::default());
    // Another process with the same id made it anew
    let other = part.with_file_name("b.part");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, "other").unwrap();
    let id = a.downloads[0].id;
    act(&mut a, Action::Cancel(id));
    assert_eq!((statuses(&a), other.is_file()), (vec![DownloadStatus::Cancelled], true));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_a_full_disk_stopped_is_retried_or_dismissed() {
    for retry in [true, false] {
        let dir = temp_dir();
        let mut a = downloading(&dir, AppConfig::default());
        let id = a.downloads[0].id;
        let part = dir.join("stage/baxter-1-0/a.part");
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::fs::write(&part, "123").unwrap();
        let resume = Resume { part: part.clone(), url: "u".into(), total: 9 };
        let _ = a.update(Message::Download { id, event: DownloadEvent::Started { resume, offset: 0 } });
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Err(full.into())) });
        assert_eq!((statuses(&a), part.is_file()), (vec![DownloadStatus::Failed], true));
        // These spare what can still go on
        act(&mut a, Action::ClearFinished);
        clear_item(&mut a, Item::History);
        assert_eq!((a.downloads.len(), part.is_file()), (1, true));
        if retry {
            act(&mut a, Action::Retry(id));
            assert_eq!(a.downloads[0].options.resume.as_ref().map(|r| &r.part), Some(&part));
        } else {
            act(&mut a, Action::Dismiss(id));
            assert!(a.downloads.is_empty() && !part.parent().unwrap().exists());
        }
        drop(a);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn cancelling_what_is_paused_finds_a_partial_file_that_is_back() {
    let dir = temp_dir();
    let mut a = downloading(&dir, AppConfig::default());
    let id = a.downloads[0].id;
    // Not where the next start stages, and away then
    let (old, away) = (dir.join("old"), dir.join("away"));
    let part = old.join("baxter-1-0/a.part");
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "123").unwrap();
    let resume = Resume { part: part.clone(), url: "u".into(), total: 9 };
    let _ = a.update(Message::Download { id, event: DownloadEvent::Started { resume, offset: 3 } });
    act(&mut a, Action::Pause(id));
    drop(a);
    std::fs::rename(&old, &away).unwrap();
    let mut a = app(&dir, AppConfig::default());
    std::fs::rename(&away, &old).unwrap();
    act(&mut a, Action::Cancel(id));
    assert!(!part.parent().unwrap().exists() && old.exists());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_choice_that_crosses_a_pause_leaves_no_trace_of_it() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    show(&mut a, 1, 2, true);
    queue(&mut a, &[0]);
    let id = a.downloads[0].id;
    act(&mut a, Action::Pause(id));
    let groups = vec![group("Book 1"), group("Book 2")];
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Ok(Outcome::Choose(groups))) });
    assert_eq!(statuses(&a), [DownloadStatus::Choosing]);
    // By now it has only one
    open(&mut a, &["Saga"]);
    act(&mut a, Action::Download);
    assert_eq!(statuses(&a), [DownloadStatus::Downloading]);
    assert!(!a.downloads[0].options.keep_partial.load(Ordering::Relaxed));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn held_keys_reach_the_clicks() {
    let held = |modifiers| {
        let event = iced::Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers));
        // Also while a text input has the focus
        keys::on_event(event, event::Status::Captured, window::Id::unique())
    };
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..5, 2, true);
    act(&mut a, Action::Check(3));
    for (modifiers, index, now) in [(Modifiers::SHIFT, 1, vec![1, 2, 3]), (Modifiers::COMMAND, 2, vec![1, 3])] {
        let _ = a.update(held(modifiers).unwrap());
        act(&mut a, Action::Click(index));
        assert_eq!(selected(&a), now);
        assert!(a.detail.is_none());
    }
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_click_opens_a_comic_beside_the_results() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..5, 2, true);
    let is_open = |a: &App| a.detail.as_ref().map(|d| d.comic.page_url.clone());
    act(&mut a, Action::Check(3));
    act(&mut a, Action::Click(1));
    assert_eq!((is_open(&a), selected(&a)), (Some(comic(1).page_url), vec![3]));
    // The second click of a double click hits what the first one moved below the mouse
    let request = a.last_id;
    for action in [Action::Click(2), Action::Check(2), Action::QueueSelected, Action::CloseDetail] {
        act(&mut a, action);
    }
    assert_eq!((is_open(&a), selected(&a), a.last_id), (Some(comic(1).page_url), vec![3], request));
    // Nor is what is open loaded again
    click(&mut a, 1, Modifiers::empty());
    assert_eq!(a.last_id, request);
    // With one open nothing moves, so the next click counts at once
    act(&mut a, Action::Click(2));
    act(&mut a, Action::Click(4));
    assert_eq!(is_open(&a), Some(comic(4).page_url));
    act(&mut a, Action::CloseDetail);
    act(&mut a, Action::Click(0));
    assert_eq!(is_open(&a), None, "a second click on the button that closed it");
    // Keys always count
    click(&mut a, 0, Modifiers::empty());
    press(&mut a, Modifiers::empty(), ESCAPE);
    act(&mut a, Action::Click(1));
    assert_eq!(is_open(&a), Some(comic(1).page_url));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_was_said_of_a_comic_is_kept_for_the_session() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { comicvine_enabled: true, comicvine_api_key: "k".into(), ..AppConfig::default() });
    bring(&mut a, 0..3, 2, true);
    // Open a comic, and say which requests that led to: of ComicVine and of its page
    let go = |a: &mut App, index: usize| {
        let last = a.last_id;
        act(a, Action::Open(index));
        (last + 1..=a.last_id).collect::<Vec<_>>()
    };
    let page = |a: &mut App, id, result: anyhow::Result<&[&str]>| {
        let details = |groups: &[&str]| ComicDetails { groups: groups.iter().map(|g| group(g)).collect(), ..Default::default() };
        let _ = a.update(Message::Details { id, result: result.map(details) });
    };
    let vine = |a: &mut App, id, result: anyhow::Result<()>| {
        let _ = a.update(Message::Vine { id, result: result.map(|()| VineAnswer { matches: Vec::new(), meta: None }) });
    };
    let books = |a: &App| a.detail.as_ref().unwrap().picker.as_ref().map(|p| p.groups.len());
    let note = |a: &App| a.detail.as_ref().unwrap().vine.note.clone();

    // Clicking on through them, late answers are for no other comic, and are not kept
    let first = go(&mut a, 0);
    let second = go(&mut a, 1);
    vine(&mut a, first[0], Ok(()));
    page(&mut a, first[1], Ok(&["Book 1", "Book 2"]));
    assert_eq!((books(&a), note(&a)), (None, None));
    assert!(a.pages.is_empty() && a.vine_answers.is_empty());
    // Nor are errors
    vine(&mut a, second[0], Err(anyhow::anyhow!("offline")));
    page(&mut a, second[1], Err(anyhow::anyhow!("offline")));
    assert_eq!(note(&a).as_deref(), Some("offline"));
    assert!(a.pages.is_empty() && a.vine_answers.is_empty());

    let first = go(&mut a, 0);
    vine(&mut a, first[0], Ok(()));
    page(&mut a, first[1], Ok(&["Book 1", "Book 2"]));
    act(&mut a, Action::Tick(0));
    go(&mut a, 1);
    // Back again, it is all there at once, with nothing ticked
    let again = go(&mut a, 0);
    assert_eq!((books(&a), note(&a).as_deref()), (Some(2), Some("No ComicVine match")));
    assert!(a.detail.as_ref().unwrap().picker.as_ref().unwrap().chosen().is_empty());
    assert_eq!(again.len(), 1, "the page is not asked for");
    // One that came late does not replace it
    page(&mut a, first[1], Ok(&["Book 1"]));
    assert_eq!(books(&a), Some(2));

    // A refresh asks the page again, but not ComicVine
    act(&mut a, Action::CloseDetail);
    act(&mut a, Action::ApplyFilters);
    bring(&mut a, 0..3, 2, true);
    assert_eq!(go(&mut a, 0).len(), 2);
    assert_eq!((books(&a), note(&a).as_deref()), (None, Some("No ComicVine match")));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_choice_of_books_asks_the_page_anew() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..1, 2, true);
    queue(&mut a, &[0]);
    let id = a.downloads[0].id;
    let groups = vec![group("Book 1"), group("Book 2")];
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Ok(Outcome::Choose(groups))) });
    open(&mut a, &["Book 1", "Book 2"]);
    assert_eq!(a.pages.len(), 1);
    act(&mut a, Action::ChooseBooks(id));
    assert!(a.detail.as_ref().unwrap().picker.is_none(), "it is on its way");
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_finished_comic_shows_its_first_pages_beside_the_results() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..2, 2, true);
    let strip = |a: &App| a.detail.as_ref().unwrap().strip.as_ref().map(|s| (s.download, s.pages.as_ref().map(Vec::len)));
    queue(&mut a, &[0]);
    act(&mut a, Action::Open(0));
    assert_eq!(strip(&a), None);
    // As soon as it is known that it has pages
    let id = a.downloads[0].id;
    let _ = a.update(Message::Download { id, event: saved(&dir) });
    assert!(a.detail.as_ref().unwrap().owned.is_some());
    let _ = a.update(Message::Peekable([id].into()));
    assert_eq!(strip(&a), Some((id, None)));
    let _ = a.update(Message::Strip { download: id + 1, pages: Vec::new() });
    assert_eq!(strip(&a), Some((id, None)));
    let _ = a.update(Message::Strip { download: id, pages: Vec::new() });
    assert_eq!(strip(&a), Some((id, Some(0))));
    act(&mut a, Action::Open(1));
    assert_eq!(strip(&a), None);
    act(&mut a, Action::Open(0));
    assert_eq!(strip(&a), Some((id, None)));
    // Its files are gone
    let _ = a.update(Message::Peekable([].into()));
    assert_eq!(strip(&a), None);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn keys_select_and_open_only_in_browse() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..5, 2, true);
    let all = |a: &mut App| press(a, Modifiers::COMMAND, letter("a"));
    let enter = |a: &mut App| press(a, Modifiers::empty(), ENTER);
    enter(&mut a);
    assert!(a.detail.is_none(), "nothing is selected");
    all(&mut a);
    assert_eq!(selected(&a), [0, 1, 2, 3, 4]);
    enter(&mut a);
    assert!(a.detail.is_none(), "several are selected");
    press(&mut a, Modifiers::empty(), ESCAPE);
    assert!(selected(&a).is_empty());

    act(&mut a, Action::Check(2));
    enter(&mut a);
    assert_eq!(a.detail.as_ref().map(|d| d.comic.page_url.clone()), Some(comic(2).page_url));
    // It closes the comic first
    press(&mut a, Modifiers::empty(), ESCAPE);
    assert_eq!((selected(&a), a.detail.is_none()), (vec![2], true));

    act(&mut a, Action::Show(View::Downloads));
    for key in [ESCAPE, ENTER] {
        press(&mut a, Modifiers::empty(), key);
    }
    all(&mut a);
    act(&mut a, Action::Show(View::Browse));
    assert_eq!((selected(&a), a.detail.is_none()), (vec![2], true));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn all_is_the_page_or_what_was_loaded_if_it_scrolls() {
    let dir = temp_dir();
    let mut a = app(&dir, config(ViewMode::Scroll));
    bring(&mut a, 0..50, 5, false);
    let all = |a: &mut App| {
        press(a, Modifiers::COMMAND, letter("a"));
        selected(a)
    };
    assert_eq!(all(&mut a), (0..50).collect::<Vec<_>>());
    act(&mut a, Action::ViewAs(ViewMode::Grid));
    assert_eq!(all(&mut a), (0..12).collect::<Vec<_>>());
    act(&mut a, Action::NextPage);
    assert_eq!(selected(&a), (0..12).collect::<Vec<_>>(), "turning the page keeps it");
    assert_eq!(all(&mut a), (12..24).collect::<Vec<_>>());
    act(&mut a, Action::ViewAs(ViewMode::List));
    assert_eq!(all(&mut a), (0..24).collect::<Vec<_>>());
    // The last page is short, and still on its way
    act(&mut a, Action::NextPage);
    act(&mut a, Action::NextPage);
    assert!(a.browse.loading.is_some());
    assert_eq!(all(&mut a), [48, 49]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();

    // Of a page of which nothing is there yet, there is nothing to select
    let dir = temp_dir();
    let mut a = app(&dir, config(ViewMode::Grid));
    bring(&mut a, 0..12, 2, false);
    act(&mut a, Action::Check(3));
    act(&mut a, Action::NextPage);
    assert_eq!((a.browse.drawn().0, all(&mut a)), (0..0, vec![3]));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_selection_lasts_as_long_as_its_results() {
    let dir = temp_dir();
    let mut a = app(&dir, config(ViewMode::Scroll));
    bring(&mut a, 0..12, 2, false);
    click(&mut a, 1, Modifiers::COMMAND);
    click(&mut a, 3, Modifiers::COMMAND);
    // Other views of the same comics, and more of them
    for view in [ViewMode::List, ViewMode::Grid, ViewMode::Scroll] {
        act(&mut a, Action::ViewAs(view));
        assert_eq!(selected(&a), [1, 3], "{view:?}");
    }
    act(&mut a, Action::NextPage);
    bring(&mut a, 12..24, 3, false);
    assert_eq!((selected(&a), a.browse.comics.len()), (vec![1, 3], 24));
    // Also from where the last click was
    click(&mut a, 13, Modifiers::SHIFT);
    assert_eq!(selected(&a), (3..14).collect::<Vec<_>>());

    act(&mut a, Action::Query("saga".into()));
    for action in [Action::Feed(FeedSource::Marvel), Action::Search, Action::ApplyFilters] {
        act(&mut a, Action::SelectAll);
        assert_eq!(selected(&a).len(), a.browse.comics.len());
        act(&mut a, action);
        // The old comics are there until the new ones are, but not on screen
        act(&mut a, Action::SelectAll);
        assert!(selected(&a).is_empty());
        bring(&mut a, 0..12, 2, false);
        assert!(selected(&a).is_empty());
        // Nor does a range start from an old one
        click(&mut a, 5, Modifiers::SHIFT);
        assert_eq!(selected(&a), [5]);
    }
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Answer the last request with comics of these years, 0 for none, numbered from `first` on
fn bring_years(a: &mut App, first: u32, years: &[u32], end: bool) {
    let dated = |(n, year): (u32, &u32)| ComicResult { year: (*year > 0).then(|| year.to_string()), ..comic(n) };
    let batch = Batch { comics: (first..).zip(years).map(dated).collect(), next: 9, end };
    let _ = a.update(Message::Feed { id: a.last_id, result: Ok(batch) });
}

/// The numbers of the comics, as they are listed
fn listed(a: &App) -> Vec<u32> {
    a.browse.comics.iter().map(|c| c.page_url.rsplit('/').next().unwrap().parse().unwrap()).collect()
}

#[test]
fn what_loads_later_is_sorted_in() {
    let dir = temp_dir();
    for view in [ViewMode::Scroll, ViewMode::Grid, ViewMode::List] {
        let mut a = app(&dir, config(view));
        bring_years(&mut a, 0, &[2020, 0, 2024, 2020], false);
        act(&mut a, Action::Sort(SortBy::YearNewest));
        assert_eq!(listed(&a), [2, 0, 3, 1], "{view:?}");
        act(&mut a, Action::NextPage);
        act(&mut a, Action::OpenMenu { at: Point::ORIGIN, on: Some(0) });
        bring_years(&mut a, 4, &[2020, 2026, 0], true);
        assert_eq!(listed(&a), [5, 2, 0, 3, 4, 1, 6], "{view:?}");
        assert_eq!((a.browse.shown(), a.browse.menu), (0..7, None), "{view:?}");
        // Back to that of the site
        act(&mut a, Action::Sort(SortBy::Default));
        assert_eq!(listed(&a), [0, 1, 2, 3, 4, 5, 6], "{view:?}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn another_order_starts_at_the_first_page_with_nothing_selected() {
    let dir = temp_dir();
    let mut a = app(&dir, config(ViewMode::Grid));
    bring_years(&mut a, 0, &[2020; 12], false);
    act(&mut a, Action::NextPage);
    bring_years(&mut a, 12, &[2021; 12], false);
    click(&mut a, 13, Modifiers::COMMAND);
    // The third page is on its way
    act(&mut a, Action::NextPage);
    act(&mut a, Action::Sort(SortBy::YearNewest));
    assert!(selected(&a).is_empty());
    assert_eq!((a.browse.shown(), listed(&a)[0]), (0..12, 12));
    // It is kept, but does not turn the page
    bring_years(&mut a, 24, &[2022; 12], false);
    assert_eq!((a.browse.shown(), listed(&a)[0], a.browse.comics.len()), (0..12, 24, 36));
    // Nor does a range start from the old click
    click(&mut a, 5, Modifiers::SHIFT);
    assert_eq!(selected(&a), [5]);
    // The same order again changes nothing
    act(&mut a, Action::NextPage);
    act(&mut a, Action::Sort(SortBy::YearNewest));
    assert_eq!((a.browse.shown(), selected(&a)), (12..24, vec![5]));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_order_lasts_until_search_and_feeds_change_places() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    let search = |query: &str| FeedSource::Search(query.into());
    for (from, action, kept) in [
        (FeedSource::Latest, Action::Feed(FeedSource::Marvel), true),
        (FeedSource::Latest, Action::ApplyFilters, true),
        (FeedSource::Latest, Action::ClearFilters, false),
        (FeedSource::Latest, Action::Feed(search("saga")), false),
        (search("saga"), Action::Feed(search("batman")), true),
        (search("saga"), Action::ApplyFilters, true),
        (search("saga"), Action::ClearFilters, false),
        (search("saga"), Action::Feed(FeedSource::Latest), false),
    ] {
        let what = format!("{from:?}, {action:?}");
        act(&mut a, Action::Feed(from));
        bring_years(&mut a, 0, &[2020, 2024], true);
        act(&mut a, Action::Sort(SortBy::YearNewest));
        assert_eq!(listed(&a), [1, 0], "{what}");
        act(&mut a, action);
        assert_eq!(a.browse.sort, if kept { SortBy::YearNewest } else { SortBy::Default }, "{what}");
        // If that cannot be loaded, what is still there is in the order that is named
        let _ = a.update(Message::Feed { id: a.last_id, result: Err(anyhow::anyhow!("offline")) });
        assert_eq!(listed(&a), if kept { [1, 0] } else { [0, 1] }, "{what}");
    }
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn selected_comics_are_queued_as_listed_but_for_those_on_their_way() {
    use DownloadStatus::{Cancelled, Completed, Downloading, Paused, Pending};
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    bring(&mut a, 0..6, 2, true);
    queue(&mut a, &[4, 1]);
    assert_eq!((statuses(&a), selected(&a)), (vec![Downloading, Pending], vec![]));
    let pages = |a: &App| a.downloads.iter().map(|t| t.url.clone()).collect::<Vec<_>>();
    assert_eq!(pages(&a), [1, 4].map(|n| comic(n).page_url));
    let paused = a.downloads[1].id;
    act(&mut a, Action::Pause(paused));

    // Nothing is left to queue of these, and they stay selected
    queue(&mut a, &[4, 1]);
    assert_eq!((statuses(&a), selected(&a)), (vec![Downloading, Paused], vec![1, 4]));
    act(&mut a, Action::SelectAll);
    assert_eq!(a.queueable().count(), 4);
    // The second click on a button of the dialog may land on that of the bar
    act(&mut a, Action::Open(0));
    act(&mut a, Action::CloseDetail);
    act(&mut a, Action::QueueSelected);
    assert_eq!(a.downloads.len(), 2);
    (a.browse.uncovered, a.browse.opened) = (None, None);
    act(&mut a, Action::QueueSelected);
    assert_eq!(pages(&a), [1, 4, 0, 2, 3, 5].map(|n| comic(n).page_url));
    assert!(selected(&a).is_empty());
    // Nor does its own second click queue anything
    act(&mut a, Action::QueueSelected);
    assert_eq!(a.downloads.len(), 6);

    // What is over can be downloaded again
    let (done, cancelled) = (a.downloads[0].id, a.downloads[2].id);
    let _ = a.update(Message::Download { id: done, event: saved(&dir) });
    act(&mut a, Action::Cancel(cancelled));
    let _ = a.update(Message::Download { id: cancelled, event: DownloadEvent::Finished(Ok(Outcome::Cancelled)) });
    queue(&mut a, &[0, 1, 2]);
    assert_eq!(statuses(&a), [Completed, Paused, Cancelled, Downloading, Pending, Pending, Pending, Pending]);
    assert_eq!(pages(&a)[6..], [0, 1].map(|n| comic(n).page_url));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_answer_about_folders_counts_only_until_they_are_edited() {
    let dir = temp_dir();
    std::fs::write(dir.join("file"), "").unwrap();
    let bad = dir.join("file/below").display().to_string();
    let good = dir.join("new").display().to_string();
    let mut a = app(&dir, AppConfig::default());
    // Without the answers that the helpers give
    let send = |a: &mut App, edit| drop(a.update(Message::Action(Action::Settings(edit))));
    let answer = |a: &mut App, asked, typed: &str| {
        let wrong = look(vec![(Field::OutputDir, typed.into())]);
        drop(a.update(Message::Folders { asked, wrong }));
    };
    send(&mut a, Edit::Type(Field::OutputDir, bad.clone()));
    let first = a.folders.asked;
    // Typed on while the drive wakes up. Only one look runs at a time.
    send(&mut a, Edit::Type(Field::OutputDir, good.clone()));
    assert!(a.folders.looking && a.folders.asked > first);
    answer(&mut a, first, &bad);
    assert_eq!((wrong(&a), a.folders.looking), (vec![], true), "that was about the old text");
    let second = a.folders.asked;
    answer(&mut a, second, &good);
    assert_eq!((wrong(&a), a.folders.looking), (vec![], false));

    // What is wrong stays while other things are edited, and goes with the text
    type_in(&mut a, Field::OutputDir, &bad);
    assert_eq!(wrong(&a), [Field::OutputDir]);
    send(&mut a, Edit::Set(|c| c.convert_cbr ^= true));
    assert_eq!((wrong(&a), a.folders.looking), (vec![Field::OutputDir], false));
    send(&mut a, Edit::Type(Field::OutputDir, good.clone()));
    assert_eq!(wrong(&a), []);
    look_at_folders(&mut a);

    // Saving looks again, as the folder may have become a file
    let path = dir.join("config.toml");
    std::fs::write(&good, "").unwrap();
    edit(&mut a, Edit::Save);
    assert_eq!((wrong(&a), path.exists(), a.settings.is_dirty()), (vec![Field::OutputDir], false, true));
    std::fs::remove_file(&good).unwrap();
    type_in(&mut a, Field::OutputDir, &good);

    // An edit while that look runs takes the save back: it is not what was to be saved
    send(&mut a, Edit::Save);
    send(&mut a, Edit::Type(Field::Concurrent, "3".into()));
    look_at_folders(&mut a);
    assert!(!path.exists() && a.settings.is_dirty());
    // The limits of the grid do not, as they are saved on their own
    send(&mut a, Edit::Save);
    send(&mut a, Edit::Rows(Some(2)));
    assert_eq!(a.settings.note.as_ref().unwrap().1.as_deref(), Ok("Grid limits saved"));
    assert_eq!(config::load(&path).unwrap().unwrap().max_concurrent_downloads, 2);
    look_at_folders(&mut a);
    let saved = config::load(&path).unwrap().unwrap();
    assert_eq!((saved.max_concurrent_downloads, saved.grid_visible_rows, a.settings.is_dirty()), (3, Some(2), false));
    std::fs::remove_file(&path).unwrap();
    send(&mut a, Edit::Type(Field::Concurrent, "4".into()));
    look_at_folders(&mut a);
    // Closing does not wait for it, but does not lose the save either
    send(&mut a, Edit::Save);
    assert!(!path.exists());
    let _ = a.update(Message::Close);
    let saved = config::load(&path).unwrap().unwrap();
    assert_eq!((saved.output_dir, saved.max_concurrent_downloads), (good, 4));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A history with a download that was broken off, a paused one and a finished one that is to be
/// synced; the partial files of the first two, and a directory that nobody needs
fn earlier(dir: &Path) -> ([PathBuf; 2], PathBuf) {
    let parts = [1, 2].map(|n| dir.join(format!("stage/baxter-1-{n}/a.part")));
    let orphan = dir.join("stage/baxter-1-9");
    let entry = |id: u64, part: Option<&PathBuf>, state: &str, more: serde_json::Value| {
        let mut entry = serde_json::json!({
            "id": id, "title": format!("Saga #{id}"), "url": format!("http://127.0.0.1:1/{id}"),
            "destination": dir.join("out"), "download_url": "u", "part": part, "state": state, "total_bytes": 9,
        });
        entry.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        entry
    };
    let items = [
        entry(1, Some(&parts[0]), "Downloading", serde_json::json!({})),
        entry(2, Some(&parts[1]), "Queued", serde_json::json!({"paused": true})),
        entry(3, None, "Finished", serde_json::json!({"sync": "Queued", "folder": dir, "files": [dir.join("gone.cbz")]})),
    ];
    for part in &parts {
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::fs::write(part, "123").unwrap();
    }
    std::fs::create_dir_all(&orphan).unwrap();
    let history = serde_json::json!({"schema_version": 1, "items": items});
    std::fs::write(dir.join("history.json"), history.to_string()).unwrap();
    (parts, orphan)
}

#[test]
fn earlier_downloads_wait_until_the_staging_directories_are_clean() {
    use DownloadStatus::{Downloading, Paused, Pending};
    let dir = temp_dir();
    let ([running, paused], orphan) = earlier(&dir);
    let config = AppConfig { rsync_destination: "/nowhere".into(), rsync_auto_sync: true, ..AppConfig::default() };
    let mut a = starting(&dir, config, None);
    // They are listed at once, but nothing starts and nothing is touched
    assert_eq!((statuses(&a)[..2].to_vec(), a.active.len(), a.syncing.is_none()), (vec![Pending, Paused], 0, true));
    assert!(orphan.exists());
    // Nor by anything else that starts downloads and syncs, nor can their files be cleared
    act(&mut a, Action::Sync);
    act(&mut a, Action::ClearFinished);
    act(&mut a, Action::Dismiss(3));
    act(&mut a, Action::Resume(1));
    assert_eq!((a.downloads.len(), a.active.len(), a.syncing.is_none()), (3, 0, true));

    // One that is new does not wait, and its directory is spared, also while it is not locked
    show(&mut a, 7, 2, true);
    queue(&mut a, &[0]);
    assert_eq!((statuses(&a)[3].clone(), a.active.len()), (Downloading, 1));
    let new = dir.join(format!("stage/baxter-{}-987654", std::process::id()));
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(new.join("b.part"), "1").unwrap();

    look_at_earlier(&mut a);
    assert!(!orphan.exists() && new.join("b.part").is_file() && running.is_file() && paused.is_file());
    assert_eq!(statuses(&a)[..2], [Downloading, Paused]);
    assert_eq!((a.downloads[0].bytes_downloaded, a.downloads[1].bytes_downloaded), (3, 3));
    assert_eq!(a.downloads[2].sync, SyncState::Failed("The local files are gone".into()));
    // A second answer changes nothing
    act(&mut a, Action::Pause(1));
    let _ = a.update(Message::Recovered(Vec::new()));
    assert_eq!(statuses(&a)[..2], [Paused, Paused]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_the_user_does_with_earlier_downloads_meanwhile_is_done_afterwards() {
    use DownloadStatus::{Cancelled, Downloading, Paused, Pending};
    let dir = temp_dir();
    let ([running, paused], _) = earlier(&dir);
    let mut a = starting(&dir, AppConfig::default(), None);
    act(&mut a, Action::Resume(2));
    act(&mut a, Action::Cancel(1));
    assert_eq!((statuses(&a)[..2].to_vec(), a.active.len()), (vec![Cancelled, Pending], 0));
    act(&mut a, Action::Retry(1));
    assert_eq!(statuses(&a)[0], Cancelled, "its files may still be cleaned up");
    assert!(running.is_file() && paused.is_file());
    look_at_earlier(&mut a);
    assert_eq!(statuses(&a)[..2], [Cancelled, Downloading]);
    assert_eq!(a.downloads[1].options.resume.as_ref().map(|r| &r.part), Some(&paused));
    assert!(!running.parent().unwrap().exists() && paused.is_file());
    drop(a);

    // Resumed and paused again, it stays paused, also if the look failed
    let ([running, paused], _) = earlier(&dir);
    let mut a = starting(&dir, AppConfig::default(), None);
    act(&mut a, Action::Resume(2));
    act(&mut a, Action::PauseAll);
    let _ = a.update(Message::Recovered(Vec::new()));
    assert_eq!((statuses(&a)[..2].to_vec(), a.active.len()), (vec![Paused, Paused], 0));
    assert_eq!(a.downloads[1].options.resume.as_ref().map(|r| &r.part), Some(&paused));
    assert!(running.is_file() && paused.is_file());
    drop(a);

    // Cleared meanwhile, it does not come back
    let _ = earlier(&dir);
    let mut a = starting(&dir, AppConfig::default(), None);
    let found = a.look_at_earlier()();
    a.downloads.retain(|t| t.id != 3);
    let _ = a.update(Message::Recovered(found));
    assert_eq!(a.downloads.iter().map(|t| t.id).collect::<Vec<_>>(), [1, 2]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A look at what is left locks the directories for a moment. The clean-up would then pass over
/// one whose download was whole, and delete it as one that nobody needs.
#[test]
fn storage_does_not_look_at_the_staging_directories_while_they_are_cleaned_up() {
    let dir = temp_dir();
    let ([part, _], _) = earlier(&dir);
    // Killed while it worked on the whole file, which has its own name then
    std::fs::remove_file(&part).unwrap();
    std::fs::write(part.with_file_name("a.cbz"), "123456789").unwrap();
    let mut a = starting(&dir, AppConfig::default(), None);
    act(&mut a, Action::Show(View::Settings));
    assert!(!a.sweep().stores.iter().any(|(item, _)| *item == Item::Leftovers));
    assert_eq!(a.stored(Item::Leftovers), (false, "Calculating…".into()));
    look_at_earlier(&mut a);
    assert_eq!((std::fs::read(&part).unwrap(), a.downloads[0].bytes_downloaded), (b"123456789".to_vec(), 9));
    assert!(a.sweep().stores.iter().any(|(item, _)| *item == Item::Leftovers));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Draw a box with these keys held, over these comics one after the other
fn drag(a: &mut App, modifiers: Modifiers, over: &[&[usize]]) {
    let _ = a.update(Message::Modifiers(modifiers));
    act(a, Action::Drag(Drag::Start));
    // Only those at the start count
    let _ = a.update(Message::Modifiers(Modifiers::empty()));
    for over in over {
        act(a, Action::Drag(Drag::Over(over.to_vec())));
    }
}

#[test]
fn a_box_selects_as_the_keys_say() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..9, 2, true);
    let (plain, shift, ctrl) = (Modifiers::empty(), Modifiers::SHIFT, Modifiers::COMMAND);
    type Case = (Modifiers, &'static [&'static [usize]], &'static [usize]);
    let cases: [Case; 8] = [
        (plain, &[], &[]),
        (plain, &[&[2, 3], &[2, 3, 4]], &[2, 3, 4]),
        (plain, &[&[2, 3], &[]], &[]),
        (shift, &[], &[0, 1]),
        (shift, &[&[1, 2, 3], &[1, 2]], &[0, 1, 2]),
        (shift | ctrl, &[&[1, 2]], &[0, 1, 2]),
        // What the box leaves is as it was
        (ctrl, &[&[0, 1, 2], &[1, 2]], &[0, 2]),
        (ctrl, &[&[1, 2], &[]], &[0, 1]),
    ];
    for (modifiers, over, expected) in cases {
        act(&mut a, Action::ClearSelection);
        click(&mut a, 0, ctrl);
        click(&mut a, 1, ctrl);
        drag(&mut a, modifiers, over);
        assert_eq!(selected(&a), expected, "{modifiers:?} {over:?}");
        act(&mut a, Action::Drag(Drag::End(over.last().and_then(|over| over.first().copied()))));
        assert_eq!(selected(&a), expected, "{modifiers:?} {over:?}");

        // Cancelled, all is as before, also where a range starts
        act(&mut a, Action::ClearSelection);
        click(&mut a, 0, ctrl);
        click(&mut a, 1, ctrl);
        drag(&mut a, modifiers, over);
        act(&mut a, Action::Drag(Drag::Cancel));
        assert_eq!(selected(&a), [0, 1], "{modifiers:?} {over:?}");
        click(&mut a, 3, shift);
        assert_eq!(selected(&a), [1, 2, 3]);
    }
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_range_goes_on_from_a_box() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..9, 2, true);
    click(&mut a, 8, Modifiers::empty());
    drag(&mut a, Modifiers::empty(), &[&[2, 3, 4]]);
    act(&mut a, Action::Drag(Drag::End(Some(4))));
    click(&mut a, 6, Modifiers::SHIFT);
    assert_eq!(selected(&a), [4, 5, 6]);
    // One that adds nothing leaves the start, and one that selects nothing takes it away
    drag(&mut a, Modifiers::SHIFT, &[]);
    act(&mut a, Action::Drag(Drag::End(None)));
    click(&mut a, 5, Modifiers::SHIFT);
    assert_eq!(selected(&a), [4, 5]);
    drag(&mut a, Modifiers::empty(), &[]);
    act(&mut a, Action::Drag(Drag::End(None)));
    click(&mut a, 7, Modifiers::SHIFT);
    assert_eq!(selected(&a), [7]);

    // Other results come up meanwhile
    drag(&mut a, Modifiers::empty(), &[&[2]]);
    act(&mut a, Action::ApplyFilters);
    act(&mut a, Action::Drag(Drag::Over(vec![2, 3])));
    assert!(selected(&a).is_empty());
    act(&mut a, Action::Drag(Drag::Cancel));
    assert!(selected(&a).is_empty());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_click_between_comics_selects_nothing_unless_keys_are_held() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..5, 2, true);
    act(&mut a, Action::Check(1));
    act(&mut a, Action::OpenMenu { at: Point::ORIGIN, on: None });
    for held in [Modifiers::SHIFT, Modifiers::COMMAND] {
        let _ = a.update(Message::Modifiers(held));
        act(&mut a, Action::ClickGap);
        assert_eq!(selected(&a), [1], "{held:?}");
    }
    let _ = a.update(Message::Modifiers(Modifiers::empty()));
    act(&mut a, Action::ClickGap);
    assert!(selected(&a).is_empty() && a.browse.menu.is_none());
    // Nor does a range start from there
    click(&mut a, 3, Modifiers::SHIFT);
    assert_eq!(selected(&a), [3]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Right click a comic, or none, and say what the menu has. What cannot be used now is in brackets.
fn menu(a: &mut App, on: Option<usize>) -> Vec<String> {
    act(a, Action::OpenMenu { at: Point::new(9.0, 9.0), on });
    let items = a.menu_items(a.browse.menu.unwrap());
    items.into_iter().map(|(label, action)| if action.is_some() { label } else { format!("[{label}]") }).collect()
}

/// Pick this from the open menu
fn pick(a: &mut App, label: &str) {
    let items = a.menu_items(a.browse.menu.unwrap());
    let action = items.into_iter().find(|(l, _)| l == label).and_then(|(_, action)| action);
    act(a, action.unwrap_or_else(|| panic!("no {label}")));
    assert!(a.browse.menu.is_none(), "{label}");
}

#[test]
fn a_right_click_selects_only_what_is_not_selected_yet() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..6, 2, true);
    let single = ["Download", "Details", "Open page", "Copy link"];
    assert_eq!(menu(&mut a, None), ["Select all", "Refresh"]);
    assert_eq!(menu(&mut a, Some(2)), single);
    assert_eq!(selected(&a), [2]);
    // The next range starts there
    click(&mut a, 4, Modifiers::SHIFT);
    assert_eq!(menu(&mut a, Some(3)), ["Download (3)", "Clear selection"]);
    assert_eq!(selected(&a), [2, 3, 4]);
    assert_eq!(menu(&mut a, None), ["Select all", "Clear selection", "Refresh"]);
    assert_eq!(selected(&a), [2, 3, 4]);
    assert_eq!(menu(&mut a, Some(0)), single);
    assert_eq!(selected(&a), [0]);
    assert_eq!(menu(&mut a, Some(0)), single);

    menu(&mut a, None);
    pick(&mut a, "Select all");
    assert_eq!(selected(&a).len(), 6);
    menu(&mut a, Some(1));
    pick(&mut a, "Clear selection");
    assert!(selected(&a).is_empty());
    menu(&mut a, Some(1));
    pick(&mut a, "Details");
    assert_eq!(a.detail.as_ref().map(|d| d.comic.page_url.clone()), Some(comic(1).page_url));
    act(&mut a, Action::CloseDetail);
    menu(&mut a, None);
    pick(&mut a, "Refresh");
    assert!(a.browse.loading.is_some());
    // While there are only placeholders
    assert_eq!(menu(&mut a, None), ["[Select all]", "Refresh"]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_menu_closes_with_whatever_else_is_done() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..6, 2, true);
    for action in [
        Action::CloseMenu,
        Action::Click(1),
        Action::ClickGap,
        Action::Scrolled { y: 60.0, height: 100.0, content: 1000.0, columns: 6, pitch: 600.0 },
        Action::Show(View::Downloads),
        Action::Show(View::Browse),
        Action::Open(0),
        Action::ApplyFilters,
    ] {
        menu(&mut a, None);
        let said = format!("{action:?}");
        act(&mut a, action);
        assert!(a.browse.menu.is_none(), "{said}");
    }
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_menu_offers_what_the_downloads_of_the_comic_allow() {
    use DownloadStatus::{Downloading, Paused, Pending};
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    bring(&mut a, 0..4, 2, true);
    for index in [0, 1] {
        menu(&mut a, Some(index));
        pick(&mut a, "Download");
    }
    assert_eq!(statuses(&a), [Downloading, Pending]);
    let with = |more: &[&str]| {
        let all = ["[Download]", "Details", "Open page", "Copy link"].iter().chain(more);
        all.map(|s| s.to_string()).collect::<Vec<_>>()
    };
    for index in [0, 1] {
        assert_eq!(menu(&mut a, Some(index)), with(&["Pause"]));
    }
    // Only those of this comic
    pick(&mut a, "Pause");
    assert_eq!(statuses(&a), [Downloading, Paused]);
    assert_eq!(menu(&mut a, Some(1)), with(&["Resume"]));
    menu(&mut a, Some(0));
    pick(&mut a, "Pause");
    assert_eq!(statuses(&a), [Paused, Paused]);
    // It still stops
    assert_eq!(menu(&mut a, Some(0)), with(&["[Resume]"]));
    let id = a.downloads[0].id;
    let _ = a.update(Message::Download { id, event: DownloadEvent::Finished(Ok(Outcome::Cancelled)) });
    menu(&mut a, Some(0));
    pick(&mut a, "Resume");
    assert_eq!(statuses(&a), [Downloading, Paused]);
    // Nothing more to pause once all of it is there
    a.downloads[0].status = DownloadStatus::Extracting;
    assert_eq!(menu(&mut a, Some(0)), with(&[]));
    a.downloads[0].status = DownloadStatus::Choosing;
    assert_eq!(menu(&mut a, Some(0)), with(&[]));

    // Of several, those that are on their way do not count
    act(&mut a, Action::SelectAll);
    assert_eq!(menu(&mut a, Some(0)), ["Download (2)", "Clear selection"]);
    act(&mut a, Action::ClearSelection);
    click(&mut a, 0, Modifiers::COMMAND);
    click(&mut a, 1, Modifiers::COMMAND);
    assert_eq!(menu(&mut a, Some(0)), ["[Download (0)]", "Clear selection"]);

    let _ = a.update(Message::Download { id, event: saved(&dir) });
    act(&mut a, Action::ClearSelection);
    let finished = ["Download", "Details", "Open page", "Copy link", "Show folder"];
    assert_eq!(menu(&mut a, Some(0)), finished);
    assert_eq!(a.finished_folder(&comic(0).page_url), Some(&*dir));
    // Also once it is off the list, until the history is cleared
    act(&mut a, Action::ClearFinished);
    assert_eq!((a.downloads.len(), menu(&mut a, Some(0))), (1, finished.map(String::from).to_vec()));
    assert_eq!(menu(&mut a, Some(2)), finished[..4]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_status_bar_says_what_the_queue_does() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 2, ..AppConfig::default() });
    bring(&mut a, 0..4, 2, true);
    assert_eq!(a.queue_status(), "Queue idle");
    queue(&mut a, &[0, 1, 2, 3]);
    assert_eq!(a.queue_status(), "2 downloading · 2 queued");
    a.downloads[0].status = DownloadStatus::Extracting;
    let last = a.downloads[3].id;
    act(&mut a, Action::Pause(last));
    assert_eq!(a.queue_status(), "1 downloading · 1 processing · 1 queued · 1 paused");
    let turns = |a: &App| a.by_turn().iter().map(|t| t.url.rsplit('/').next().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(turns(&a), ["1", "0", "2", "3"]);
    // What is over does not count
    act(&mut a, Action::PauseAll);
    a.downloads[0].status = DownloadStatus::Completed;
    assert_eq!(a.queue_status(), "3 paused");
    assert_eq!(turns(&a), ["1", "2", "3", "0"]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_copied_link_is_said_until_the_last_one_was_long_enough() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..2, 2, true);
    menu(&mut a, Some(0));
    pick(&mut a, "Copy link");
    let first = a.browse.copied.unwrap();
    menu(&mut a, Some(1));
    pick(&mut a, "Copy link");
    let _ = a.update(Message::CopiedNoteOver(first));
    let last = a.browse.copied.unwrap();
    let _ = a.update(Message::CopiedNoteOver(last));
    assert_eq!(a.browse.copied, None);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn waiting_downloads_change_places_for_good() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    bring(&mut a, 0..5, 2, true);
    queue(&mut a, &[0, 1, 2, 3, 4]);
    let ids: Vec<u64> = a.downloads.iter().map(|t| t.id).collect();
    let order = |a: &App| a.downloads.iter().map(|t| ids.iter().position(|id| *id == t.id).unwrap()).collect::<Vec<_>>();
    act(&mut a, Action::Reorder(ids[3], Place::Earlier));
    assert_eq!(order(&a), [0, 1, 3, 2, 4]);
    // Neither before what runs, nor past the end
    act(&mut a, Action::Reorder(ids[1], Place::Earlier));
    act(&mut a, Action::Reorder(ids[4], Place::Later));
    act(&mut a, Action::Reorder(ids[0], Place::Later));
    assert_eq!(order(&a), [0, 1, 3, 2, 4]);
    assert!(!a.can_reorder(ids[0], Place::Later) && !a.can_reorder(ids[1], Place::Earlier));
    // A paused one keeps its place among them
    act(&mut a, Action::Pause(ids[1]));
    act(&mut a, Action::Reorder(ids[4], Place::First));
    assert_eq!(order(&a), [0, 4, 1, 3, 2]);
    drop(a);
    let a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    assert_eq!(order(&a), [0, 4, 1, 3, 2]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn downloads_are_filtered_searched_and_sorted() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    bring(&mut a, 0..5, 2, true);
    queue(&mut a, &[0, 1, 2, 3, 4]);
    a.downloads[2].status = DownloadStatus::Completed;
    a.downloads[3].status = DownloadStatus::Failed;
    a.downloads[4].total_bytes = 9;
    let rows = |a: &App| a.rows().iter().map(|t| t.url.rsplit('/').next().unwrap().to_string()).collect::<Vec<_>>();
    for (filter, expected) in [
        (Filter::Active, vec!["0"]),
        (Filter::Queued, vec!["1", "4"]),
        (Filter::Completed, vec!["2"]),
        (Filter::Failed, vec!["3"]),
        (Filter::All, vec!["0", "1", "4", "3", "2"]),
    ] {
        act(&mut a, Action::ShowDownloads(filter));
        assert_eq!(rows(&a), expected, "{filter:?}");
    }
    // A paused one stays at its place in the queue
    let paused = a.downloads[1].id;
    act(&mut a, Action::Pause(paused));
    assert_eq!(rows(&a), ["0", "1", "4", "3", "2"]);
    act(&mut a, Action::OrderDownloads(Order::Newest));
    assert_eq!(rows(&a), ["4", "3", "2", "1", "0"]);
    act(&mut a, Action::OrderDownloads(Order::Size));
    assert_eq!(rows(&a)[0], "4");
    act(&mut a, Action::FindDownloads(" sAgA #3".into()));
    assert_eq!(rows(&a), ["3"]);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn space_pauses_and_resumes_the_selected_download() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig { max_concurrent_downloads: 1, ..AppConfig::default() });
    bring(&mut a, 0..2, 2, true);
    queue(&mut a, &[0, 1]);
    let space = |a: &mut App| press(a, Modifiers::empty(), Key::Named(key::Named::Space));
    let id = a.downloads[1].id;
    act(&mut a, Action::Show(View::Downloads));
    space(&mut a);
    assert_eq!(a.downloads[1].status, DownloadStatus::Pending);
    act(&mut a, Action::SelectDownload(Some(id)));
    for expected in [DownloadStatus::Paused, DownloadStatus::Pending] {
        space(&mut a);
        assert_eq!(a.downloads[1].status, expected);
    }
    // Only where the selection is seen
    act(&mut a, Action::Show(View::Browse));
    space(&mut a);
    assert_eq!(a.downloads[1].status, DownloadStatus::Pending);
    act(&mut a, Action::Show(View::Downloads));
    press(&mut a, Modifiers::empty(), ESCAPE);
    assert_eq!(a.dashboard.selected, None);
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_connections_per_download_reach_those_that_run() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    let options = a.options_for("u", String::new(), None);
    let now = || options.segments.load(Ordering::Relaxed);
    assert_eq!(now(), 4);
    for (typed, used) in [("8", 8), ("9", 8), ("0", 8), ("1", 1)] {
        type_in(&mut a, Field::Segments, typed);
        edit(&mut a, Edit::Save);
        look_at_folders(&mut a);
        assert_eq!((now(), a.config.segments()), (used, used), "{typed}");
    }
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_speed_limit_is_saved_at_once_and_alone() {
    let dir = temp_dir();
    let saved = || config::load(&dir.join("config.toml")).unwrap().map(|c| (c.speed_limit_kib, c.convert_cbr));
    let mut a = app(&dir, AppConfig::default());
    edit(&mut a, Edit::Set(|c| c.convert_cbr = true));
    act(&mut a, Action::LimitSpeed(512));
    assert_eq!((saved(), a.settings.speed_limit(), a.settings.is_dirty()), (Some((512, false)), 512, true));
    act(&mut a, Action::LimitSpeed(0));
    assert_eq!((saved(), a.config.speed_limit()), (Some((0, false)), 0));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_steps_of_a_download_follow_its_events() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    bring(&mut a, 0..1, 2, true);
    queue(&mut a, &[0]);
    let id = a.downloads[0].id;
    let marks = |a: &App| steps(&a.downloads[0], false, false).into_iter().map(|(mark, _)| mark).collect::<Vec<_>>();
    use Mark::{Done, Now, Off, Todo};
    assert_eq!(marks(&a), [Now, Todo, Todo, Todo, Off, Todo, Off]);
    let mirror = DownloadMirror { label: "Main".into(), url: "u".into(), source_type: SourceType::Direct };
    let send = |a: &mut App, event| _ = a.update(Message::Download { id, event });
    send(&mut a, DownloadEvent::Mirrors(vec![mirror]));
    send(&mut a, DownloadEvent::Mirror { index: 0, state: MirrorState::Trying });
    assert_eq!(marks(&a), [Done, Now, Todo, Todo, Off, Todo, Off]);
    // What an earlier session left did not come in now
    let resume = Resume { part: dir.join("a.part"), url: "u".into(), total: 100 };
    send(&mut a, DownloadEvent::Started { resume, offset: 40 });
    send(&mut a, DownloadEvent::Progress { downloaded: 70, total: 100 });
    send(&mut a, DownloadEvent::Extracting { size: 100 });
    assert_eq!(a.dashboard.received, 60);
    send(&mut a, DownloadEvent::Step(Step::Checking));
    assert_eq!(marks(&a), [Done, Done, Done, Now, Off, Todo, Off]);
    // The next mirror starts over
    send(&mut a, DownloadEvent::Mirror { index: 0, state: MirrorState::Trying });
    assert_eq!(marks(&a), [Done, Now, Todo, Todo, Off, Todo, Off]);
    send(&mut a, saved(&dir));
    assert_eq!(marks(&a), [Done, Done, Done, Done, Off, Done, Off]);
    assert!(a.downloads[0].log.iter().any(|(_, line)| line == "Trying Main"));
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_cover_of_a_download_outlasts_the_session() {
    let dir = temp_dir();
    let mut a = app(&dir, AppConfig::default());
    let comics = vec![ComicResult { thumbnail_url: Some("http://127.0.0.1:1/c.jpg".into()), ..comic(1) }];
    let _ = a.update(Message::Feed { id: a.last_id, result: Ok(Batch { comics, next: 2, end: true }) });
    queue(&mut a, &[0]);
    drop(a);
    let mut a = app(&dir, AppConfig::default());
    assert_eq!(a.downloads[0].cover.as_deref(), Some("http://127.0.0.1:1/c.jpg"));
    // Covers take memory only while they are shown
    assert!(a.dashboard.thumbs.is_empty());
    act(&mut a, Action::Show(View::Downloads));
    assert_eq!(a.dashboard.thumbs.len(), 1);
    act(&mut a, Action::Show(View::Browse));
    assert!(a.dashboard.thumbs.is_empty());
    drop(a);
    std::fs::remove_dir_all(dir).unwrap();
}
