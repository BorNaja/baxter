//! The desktop GUI, on top of the engine. Only [`run`] opens a window.

mod browse;
mod dashboard;
mod detail;
mod downloads;
mod focus;
mod glide;
mod keys;
mod marquee;
mod menu;
mod notice;
mod peek;
mod quit;
mod settings;
mod sparkline;
mod state;
mod storage;
#[cfg(test)]
mod tests;
mod theme;
mod title;

use crate::comicvine::{self, ComicVine};
use crate::config::{self, AppConfig, ThemeName};
use crate::covers::Covers;
use crate::diskcache::DiskCache;
use crate::{download, history, signals};
use anyhow::{Context, Result};
use iced::widget::{button, column, container, mouse_area, opaque, row, space, stack, text};
use iced::{Element, Fill, Size, Subscription, Task, event, keyboard, system, window};
use state::{Action, App, Message, Setup, View};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::Once;
use std::time::Duration;

/// The title of the main window, also in the status bar of the settings
const NAME_AND_VERSION: &str = concat!("baxter ", env!("BAXTER_VERSION"));

/// Open the window, and return once it is closed
pub fn run() -> Result<()> {
    // iced would panic
    #[cfg(target_os = "linux")]
    if ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"].iter().all(|name| std::env::var_os(name).is_none_or(|v| v.is_empty())) {
        anyhow::bail!("There is no display to open the window on");
    }
    // Two would take the same file names and overwrite each other's comics and settings
    let _instance = match history::path().map(|path| history::lock_instance(&path)) {
        Some(Ok(lock)) => Some(lock),
        Some(Err(e)) if e.kind() == ErrorKind::WouldBlock => return notice::run(),
        // It cannot be known here; the history says that it is not recorded, if it cannot be locked either
        Some(Err(_)) | None => None,
    };
    let config_path = config::path();
    let (config, warning) = settings(config_path.as_deref());
    let client = download::http_client()?;
    let mut covers = Covers::new(client.clone());
    if let Some(dir) = config::cache_dir("covers") {
        covers.use_disk(DiskCache { dir, extension: "img" }, config.cover_cache_bytes());
    }
    let mut vine = ComicVine::new(client.clone());
    vine.cache = comicvine::cache();
    let setup = Setup { config, config_path, client, vine, covers, history: history::path(), warning };
    let boot = move || {
        let (app, task) = App::new(setup.clone());
        (app, Task::batch([task, Task::future(told_to_stop()).map(|()| Message::Close)]))
    };
    iced::application(boot, update, view)
        .title(NAME_AND_VERSION)
        .theme(App::theme)
        .subscription(subscription)
        .window(window::Settings { size: Size::new(1200.0, 820.0), min_size: Some(Size::new(640.0, 480.0)), ..window_settings() })
        // `App::close` lets the downloads stop first
        .exit_on_close_request(false)
        .run()
        .context("Cannot open the window")
}

/// [`App::update`], and once it closes, a limit on how long that takes: iced waits for all that
/// runs in the background, such as a look at files on a drive that never answers
fn update(app: &mut App, message: Message) -> Task<Message> {
    static LIMIT: Once = Once::new();
    let task = app.update(message);
    if app.closing {
        LIMIT.call_once(|| {
            std::thread::spawn(|| {
                // The downloads get their time first
                std::thread::sleep(downloads::SHUTDOWN_TIMEOUT + Duration::from_secs(1));
                std::process::exit(0);
            });
        });
    }
    task
}

/// Say what no window can, as there is none yet or it is closing. `eprintln` would panic if
/// nothing takes it.
fn report(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// What marks a window as one of baxter
fn window_settings() -> window::Settings {
    window::Settings {
        icon: icon(),
        #[cfg(target_os = "linux")]
        platform_specific: window::settings::PlatformSpecific { application_id: "baxter".into(), ..Default::default() },
        ..Default::default()
    }
}

/// For the title bar on Windows and X11. Wayland and macOS take that of the installed app.
fn icon() -> Option<window::Icon> {
    let image = image::load_from_memory(include_bytes!("../../assets/icons/256x256.png")).ok()?.into_rgba8();
    let (width, height) = image.dimensions();
    window::icon::from_rgba(image.into_raw(), width, height).ok()
}

/// The saved settings, or the defaults and why the file cannot be used
fn settings(path: Option<&Path>) -> (AppConfig, Option<String>) {
    let Some(path) = path else { return (AppConfig::default(), None) };
    match config::load(path) {
        Ok(found) => (found.unwrap_or_default(), None),
        Err(e) => {
            let path = config::short(path);
            let warning =
                format!("Using the default settings, as {path} cannot be used: {e:#}. Saving replaces it; the old file is kept.");
            (AppConfig::default(), Some(warning))
        }
    }
}

/// Ends on Ctrl+C or when a session manager ends the program, which then closes like
/// the window does
async fn told_to_stop() {
    match signals::stop() {
        Ok(stop) => stop.await,
        Err(_) => std::future::pending().await,
    }
}

fn subscription(app: &App) -> Subscription<Message> {
    let mut all = vec![window::close_requests().map(|_| Message::RequestQuit), event::listen_with(keys::on_event)];
    if app.peek.is_some() && app.quitting.is_none() {
        all.push(keyboard::listen().filter_map(|event| match event {
            keyboard::Event::KeyPressed { modified_key, .. } => peek::on_key(&modified_key).map(Message::Action),
            _ => None,
        }));
    }
    if !app.active.is_empty() {
        all.push(iced::time::every(dashboard::SAMPLE).map(|_| Message::Sample));
    }
    if app.settings.theme() == ThemeName::System {
        all.push(system::theme_changes().map(Message::SystemTheme));
    }
    Subscription::batch(all)
}

fn view(app: &App) -> Element<'_, Message> {
    if app.closing {
        let note = "Stopping the downloads. They go on from here next time.";
        return container(text(note).style(theme::muted)).center(Fill).into();
    }
    let page = match app.view {
        View::Browse => browse::view(app),
        View::Downloads => dashboard::view(app),
        View::Settings => settings::view(app),
    };
    let config_warning = app.config_warning.as_ref().map(|why| text(why).size(theme::BODY).into());
    let error = app.error.as_ref().map(|error| {
        let dismiss = button(text("Dismiss").size(theme::LABEL)).style(theme::secondary).on_press(Action::DismissError);
        row![text(error).size(theme::BODY).width(Fill), dismiss].spacing(theme::M).align_y(iced::Center).into()
    });
    let base = column![header(app), error_bar(config_warning), error_bar(error), page];
    let detail = app.dialog().map(|detail| {
        let panel = container(opaque(detail::view(app, detail))).center(Fill).padding(theme::XL).style(theme::scrim);
        opaque(mouse_area(panel).on_press(Action::CloseDetail))
    });
    let peek =
        app.peek.as_ref().map(|viewer| opaque(container(peek::view(viewer, theme::canvas(&app.theme()))).style(theme::page)));
    let quit = app.quitting.map(|dont_ask| opaque(quit::view(app, dont_ask)));
    let layers = [Some(base.into()), menu::view(app), detail, peek, quit, Some(keys::Shield.into())];
    // A stack in any case: without the same root, `base` would lose its scroll position
    let view: Element<'_, Action> = stack(layers.into_iter().flatten()).into();
    let gain = app.settings.touchpad_speed() as f32 / app.scale;
    glide::Glide::new(view.map(Message::Action), gain).into()
}

/// Always there, if empty: the page would lose its focus and scroll position if it moved up
fn error_bar(line: Option<Element<'_, Action>>) -> Element<'_, Action> {
    match line {
        Some(line) => container(line).padding([theme::S, theme::XL]).width(Fill).style(theme::error_bar).into(),
        None => container(space()).into(),
    }
}

fn header(app: &App) -> Element<'_, Action> {
    let tab = |label: &'static str, view: View, mark: Option<Element<'static, Action>>| {
        let label = row![text(label).size(theme::BODY)].push(mark).spacing(theme::S).align_y(iced::Center);
        button(label).padding(theme::CONTROL).style(theme::nav(app.view == view)).on_press(Action::Show(view))
    };
    let unfinished = app.unfinished();
    let count =
        container(text(unfinished).size(theme::CAPTION)).padding(theme::BADGE).style(theme::count(!app.active.is_empty()));
    // What is not saved yet is marked
    let dot = app.settings.is_dirty().then(|| container(space()).width(8).height(8).style(theme::dot).into());
    // Downloads has all of it, and Settings its own bar at the bottom
    let activity = (app.view == View::Browse).then(|| {
        let style = theme::toggle(app.activity, !app.active.is_empty());
        button(text("Activity").size(theme::LABEL)).padding(theme::CONTROL).style(style).on_press(Action::ToggleActivity)
    });
    let note = text(app.komga_note.as_deref().unwrap_or_default()).size(theme::CAPTION).style(theme::muted);
    let bar = row![
        text("baxter").size(theme::TITLE).style(theme::accent),
        space().width(12),
        tab("Browse", View::Browse, None),
        tab("Downloads", View::Downloads, (unfinished > 0).then(|| count.into())),
        tab("Settings", View::Settings, dot),
        container(note).align_right(Fill),
    ]
    .push(activity);
    column![
        container(bar.spacing(theme::S).align_y(iced::Center)).padding([theme::S, theme::XL]).width(Fill).style(theme::bar),
        theme::line()
    ]
    .into()
}
