//! Closing the window, and the question before it while something still runs.

use super::state::{Action, App, Message};
use super::theme;
use crate::config::{self, AppConfig};
use iced::advanced::widget::{operate, operation::focusable::unfocus};
use iced::widget::{button, checkbox, column, container, row, space, text};
use iced::{Element, Fill, Task};

impl App {
    /// Whether a download runs that the user did not cancel
    fn is_downloading(&self) -> bool {
        self.active.iter().any(|a| a.cancel.is_some())
    }

    pub fn is_busy(&self) -> bool {
        self.is_downloading() || self.syncing.is_some()
    }

    /// Close, or ask first if that would interrupt something
    pub fn request_quit(&mut self) -> Task<Message> {
        if !self.config.confirm_close_active || !self.is_busy() {
            return self.close();
        }
        self.browse.menu = None;
        // Asked again, it keeps its tick
        self.quitting.get_or_insert(false);
        // Or else an input below would still take the keys, Escape too
        operate(unfocus())
    }

    pub fn close_anyway(&mut self) -> Task<Message> {
        // Before the tick, which it does not know of
        self.save_unchecked();
        if self.quitting == Some(true) {
            // Only this changes in the file. A broken one stays, as this session has just the
            // defaults in its place. Nothing may keep the app open now, so an error is
            // only reported; at worst it asks again next time.
            if let Some(path) = &self.config_path
                && let Ok(found) = config::load(path)
            {
                let saved = found.unwrap_or_else(|| self.config.clone());
                if let Err(e) = config::save(path, &AppConfig { confirm_close_active: false, ..saved.clone() }, &saved) {
                    super::report(&format!("Settings not saved: {e:#}"));
                }
            }
        }
        self.close()
    }
}

pub fn view(app: &App, dont_ask: bool) -> Element<'_, Action> {
    let (question, note) = if app.is_downloading() {
        let note = "Partial downloads are kept, and resume on the next launch.";
        ("Close while a download is running?", note)
    } else if app.syncs_itself() {
        ("Close while a sync is running?", "It starts again on the next launch.")
    } else {
        ("Close while a sync is running?", "It stops, and can be started again from Downloads.")
    };
    let act = |label, style: fn(&iced::Theme, button::Status) -> button::Style, action| {
        button(text(label).size(theme::BODY)).padding(theme::LARGE).style(style).on_press(action)
    };
    let buttons = row![
        space().width(Fill),
        act("Keep open", theme::primary, Action::KeepOpen),
        act("Close anyway", theme::secondary, Action::CloseAnyway),
    ];
    let content = column![
        column![text(question).size(theme::HEADING), text(note).size(theme::LABEL).style(theme::muted)].spacing(theme::S),
        checkbox(dont_ask).label("Don't ask again").text_size(theme::BODY).on_toggle(Action::DontAskAgain),
        buttons.spacing(theme::S),
    ];
    let panel = container(content.spacing(theme::XL)).padding(theme::XL).max_width(560).style(theme::elevated);
    container(panel).center(Fill).padding(theme::XL).style(theme::scrim).into()
}
