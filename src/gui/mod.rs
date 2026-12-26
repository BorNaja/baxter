//! The desktop GUI, on top of the engine. Only [`run`] opens a window; nothing
//! here is touched by the subcommands.

mod browse;
mod detail;
mod downloads;
mod peek;
mod settings;
mod state;
#[cfg(test)]
mod tests;
mod theme;
mod title;

use crate::comicvine::{self, ComicVine};
use crate::config::{self, AppConfig};
use crate::covers::Covers;
use crate::diskcache::DiskCache;
use crate::overrides::{self, Overrides};
use crate::{download, history};
use anyhow::{Context, Result};
use iced::widget::{button, column, container, mouse_area, opaque, row, space, stack, text};
use iced::{Element, Fill, Size, Subscription, Task, keyboard, window};
use state::{Action, App, Message, Setup, View};
use std::sync::{Arc, Mutex};
use tokio::signal::unix::{SignalKind, signal};

/// Open the window, and return once it is closed
pub fn run() -> Result<()> {
    // iced would panic
    #[cfg(target_os = "linux")]
    if ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"].iter().all(|name| std::env::var_os(name).is_none_or(|v| v.is_empty())) {
        anyhow::bail!("There is no display to open the GUI on. See `baxter --help` for the commands.");
    }
    let (config, warning) = settings();
    let client = download::http_client()?;
    let mut covers = Covers::new(client.clone());
    if let Some(dir) = config::cache_dir("covers") {
        covers.use_disk(DiskCache { dir, extension: "img" }, config.cover_cache_bytes());
    }
    let mut vine = ComicVine::new(client.clone());
    vine.cache = comicvine::cache();
    let mut unread = None;
    if let Some(path) = overrides::path() {
        let (overrides, warning) = Overrides::load(path);
        vine.overrides = Arc::new(Mutex::new(overrides));
        unread = warning;
    }
    let warning = warning.or(unread);
    let setup = Setup { config, config_path: config::path(), client, vine, covers, history: history::path(), warning };
    let boot = move || {
        let (app, task) = App::new(setup.clone());
        (app, Task::batch([task, Task::future(told_to_stop()).map(|()| Message::Close)]))
    };
    iced::application(boot, App::update, view)
        .title("baxter")
        .theme(|_: &App| theme::theme())
        .subscription(subscription)
        .window(window::Settings {
            size: Size::new(1200.0, 820.0),
            min_size: Some(Size::new(640.0, 480.0)),
            #[cfg(target_os = "linux")]
            platform_specific: window::settings::PlatformSpecific { application_id: "baxter".into(), ..Default::default() },
            ..Default::default()
        })
        // `Message::Close` lets the downloads stop first
        .exit_on_close_request(false)
        .run()
        .context("Cannot open the window")
}

/// The saved settings, or the defaults and why the file cannot be used
fn settings() -> (AppConfig, Option<String>) {
    let Some(path) = config::path() else { return (AppConfig::default(), None) };
    match config::load(&path) {
        Ok(found) => (found.unwrap_or_default(), None),
        Err(e) => {
            let why = format!("{e:#}");
            let why = why.lines().next().unwrap_or_default();
            (AppConfig::default(), Some(format!("Using the default settings, {} is broken: {why}", config::short(&path))))
        }
    }
}

/// Ends on Ctrl+C or when a session manager ends the program, which then closes like
/// the window does
async fn told_to_stop() {
    let (Ok(mut interrupt), Ok(mut terminate)) = (signal(SignalKind::interrupt()), signal(SignalKind::terminate())) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
}

fn subscription(app: &App) -> Subscription<Message> {
    let keys = keyboard::listen();
    let keys = match &app.peek {
        Some(_) => keys.filter_map(|event| match event {
            keyboard::Event::KeyPressed { modified_key, .. } => peek::on_key(&modified_key).map(Message::Action),
            _ => None,
        }),
        None => keys.filter_map(|event| match event {
            keyboard::Event::KeyPressed { key: keyboard::Key::Named(keyboard::key::Named::Escape), .. } => {
                Some(Message::Action(Action::CloseDetail))
            }
            _ => None,
        }),
    };
    Subscription::batch([window::close_requests().map(|_| Message::Close), keys])
}

fn view(app: &App) -> Element<'_, Message> {
    if app.closing {
        let note = "Stopping the downloads. They go on from here next time.";
        return container(text(note).color(theme::MUTED)).center(Fill).into();
    }
    let page = match app.view {
        View::Browse => browse::view(app),
        View::Downloads => downloads::view(app),
        View::Settings => settings::view(app),
    };
    let mut content = column![header(app)];
    if let Some(error) = &app.error {
        let dismiss = button(text("Dismiss").size(13)).style(theme::secondary).on_press(Action::DismissError);
        let line = row![text(error).size(14).width(Fill), dismiss].spacing(12).align_y(iced::Center);
        content = content.push(container(line).padding([8, 20]).width(Fill).style(theme::error_bar));
    }
    let base = content.push(page);
    let detail = app.detail.as_ref().map(|detail| {
        let panel = container(opaque(detail::view(app, detail))).center(Fill).padding(28).style(theme::scrim);
        opaque(mouse_area(panel).on_press(Action::CloseDetail))
    });
    let peek = app.peek.as_ref().map(|viewer| opaque(container(peek::view(viewer)).style(theme::page)));
    // A stack in any case: without the same root, `base` would lose its scroll position
    let view: Element<'_, Action> = stack([Some(base.into()), detail, peek].into_iter().flatten()).into();
    view.map(Message::Action)
}

fn header(app: &App) -> Element<'_, Action> {
    let tab = |label: String, view: View| {
        // What is not saved yet is marked
        let dot =
            (view == View::Settings && app.settings.is_dirty()).then(|| container(space()).width(7).height(7).style(theme::dot));
        let label = row![text(label).size(15)].push(dot).spacing(7).align_y(iced::Center);
        button(label).padding([7, 14]).style(theme::nav(app.view == view)).on_press(Action::Show(view))
    };
    let downloads = match app.unfinished() {
        0 => "Downloads".to_string(),
        n => format!("Downloads ({n})"),
    };
    let bar = row![
        text("baxter").size(20).color(theme::ACCENT),
        space().width(12),
        tab("Browse".into(), View::Browse),
        tab(downloads, View::Downloads),
        tab("Settings".into(), View::Settings),
        space().width(Fill),
        text(app.komga_note.as_deref().unwrap_or_default()).size(12).color(theme::MUTED),
    ];
    container(bar.spacing(6).align_y(iced::Center)).padding([10, 20]).width(Fill).style(theme::bar).into()
}
