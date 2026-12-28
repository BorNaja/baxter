//! The part of the settings that says what baxter stores, and clears it. Each is asked about
//! first, and looked at in the background: a drive that sleeps must not hold up the window.

use super::settings::{Edit, card, line};
use super::state::{Action, App, Message};
use super::theme;
use crate::config::{self, AppConfig};
use crate::download::size;
use crate::storage::{Store, Usage};
use iced::widget::{button, column, row, text};
use iced::{Center, Element, Fill, Task};
use std::collections::HashSet;
use tokio::task::spawn_blocking;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Item {
    Covers,
    ComicVine,
    History,
    Leftovers,
    Backups,
    Settings,
}

impl Item {
    /// In the order of the enum, which is also the index of what is known of them
    const ALL: [Self; 6] = [Self::Covers, Self::ComicVine, Self::History, Self::Leftovers, Self::Backups, Self::Settings];

    fn label(self) -> &'static str {
        match self {
            Self::Covers => "Cover cache",
            Self::ComicVine => "ComicVine cache",
            Self::History => "Download history",
            Self::Leftovers => "Leftover staging folders",
            Self::Backups => "Old settings and history files",
            Self::Settings => "All settings",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Covers => "Covers of comics that were shown",
            Self::ComicVine => "What ComicVine answered in the last two weeks",
            Self::History => "Ended downloads, which also mark comics as owned",
            Self::Leftovers => "Of downloads that were broken off and are not gone on with",
            Self::Backups => "Copies of broken or replaced files. They may hold API keys",
            Self::Settings => "Back to the defaults at once, API keys and servers too",
        }
    }

    /// Before it is cleared
    fn question(self) -> &'static str {
        match self {
            Self::Covers | Self::ComicVine => "Clear it? It is fetched again when needed.",
            Self::History => "Forget them? The comics stay, but can no longer be synced from here.",
            Self::Leftovers => "Delete them? No download needs them.",
            Self::Backups => "Delete them for good?",
            Self::Settings => "Reset them now? This cannot be undone.",
        }
    }
}

#[derive(Default)]
pub struct Storage {
    /// By [`Item`]; None while it is not known
    usage: [Option<Usage>; Item::ALL.len()],
    /// Only the answer to the last request counts
    requests: [u64; Item::ALL.len()],
    /// The user is asked whether to clear it
    pub asking: Option<Item>,
}

impl App {
    /// Where an item is, unless it is not in files of its own
    fn store(&self, item: Item) -> Option<Store> {
        match item {
            Item::Covers => self.covers.disk().map(Store::Cache),
            Item::ComicVine => self.comicvine.cache.clone().map(Store::Cache),
            Item::Leftovers => Some(Store::Leftovers(Box::new(self.config.clone()), self.history.whole()?.to_vec())),
            Item::Backups => {
                let files = [self.config_path.as_deref(), self.history.path()];
                Some(Store::Backups(files.into_iter().flatten().map(Into::into).collect()))
            }
            Item::History | Item::Settings => None,
        }
    }

    /// Where it is on disk, as shown
    fn place(&self, item: Item) -> Option<String> {
        let path = match item {
            Item::Covers => self.covers.disk().map(|cache| cache.dir),
            Item::ComicVine => self.comicvine.cache.as_ref().map(|cache| cache.dir.clone()),
            Item::History => self.history.path().map(Into::into),
            Item::Leftovers => Some(self.config.staging_root()),
            Item::Settings => self.config_path.clone(),
            // Beside those two
            Item::Backups => None,
        };
        path.as_deref().map(config::short)
    }

    /// Look at everything anew
    pub fn measure_storage(&mut self) -> Task<Message> {
        Task::batch(Item::ALL.map(|item| self.measure(item)))
    }

    /// Each on its own, so that a slow drive holds up only what is on it
    fn measure(&mut self, item: Item) -> Task<Message> {
        let Some(store) = self.store(item) else {
            self.storage.usage[item as usize] = Some(Usage::default());
            return Task::none();
        };
        let id = self.next_id();
        (self.storage.requests[item as usize], self.storage.usage[item as usize]) = (id, None);
        Task::future(async move {
            let usage = spawn_blocking(move || store.usage()).await.unwrap_or_default();
            Message::Measured { item, id, usage }
        })
    }

    pub fn measured(&mut self, item: Item, id: u64, usage: Usage) {
        if self.storage.requests[item as usize] == id {
            self.storage.usage[item as usize] = Some(usage);
        }
    }

    /// The ended downloads that can be forgotten
    fn ended(&self) -> HashSet<u64> {
        let runs = |id| self.active.iter().any(|a| a.is(id));
        self.history.entries.iter().filter(|e| e.is_over() && !runs(e.id)).map(|e| e.id).collect()
    }

    /// Whether there is anything of `item`, and how much
    pub(super) fn stored(&self, item: Item) -> (bool, String) {
        match item {
            Item::History => {
                let ended = self.ended().len();
                let kept = self.history.entries.len() - ended;
                let kept = if kept > 0 { format!(", {kept} still needed") } else { String::new() };
                (ended > 0, if ended > 0 { format!("{ended} ended{kept}") } else { format!("Empty{kept}") })
            }
            Item::Settings => {
                let changed = self.config != AppConfig::default() || self.settings.is_dirty() || self.config_warning.is_some();
                (changed, if changed { "Changed" } else { "The defaults" }.into())
            }
            _ => match self.storage.usage[item as usize] {
                None => (false, "Looking...".into()),
                Some(Usage { count: 0, .. }) => (false, "Empty".into()),
                Some(Usage { count, bytes }) => {
                    let what = if item == Item::Leftovers { "folder" } else { "file" };
                    (true, format!("{count} {what}{}, {}", if count == 1 { "" } else { "s" }, size(bytes)))
                }
            },
        }
    }

    /// Clear what the user confirmed
    pub fn clear_stored(&mut self, item: Item) -> Task<Message> {
        match item {
            Item::History => {
                let ended = self.ended();
                if let Err(e) = self.history.forget(&ended) {
                    return self.tell(Err(format!("Download history not cleared: {e}")));
                }
                self.downloads.retain(|t| !ended.contains(&t.id));
                self.record(&[]);
                self.tell(Ok("Download history cleared".into()))
            }
            Item::Settings => {
                let reset = self.use_settings(AppConfig::default(), "Settings reset");
                // The old file may have been kept
                Task::batch([reset, self.measure(Item::Backups)])
            }
            _ => {
                let Some(store) = self.store(item) else { return Task::none() };
                if item == Item::ComicVine {
                    self.comicvine.forget();
                }
                // Not to be cleared twice at once
                self.storage.usage[item as usize] = None;
                Task::future(async move {
                    let result = spawn_blocking(move || store.clear()).await.unwrap_or_else(|e| Err(e.to_string()));
                    Message::Cleared { item, result }
                })
            }
        }
    }

    pub fn cleared(&mut self, item: Item, result: Result<Usage, String>) -> Task<Message> {
        let label = item.label();
        let note = result.map(|gone| format!("{label}: {} deleted", size(gone.bytes))).map_err(|why| format!("{label}: {why}"));
        Task::batch([self.tell(note), self.measure(item)])
    }
}

pub fn view(app: &App) -> Element<'_, Action> {
    let act = |label, style: fn(&iced::Theme, button::Status) -> button::Style, edit: Option<Edit>| {
        button(text(label).size(13)).padding([6, 12]).style(style).on_press_maybe(edit.map(Action::Settings))
    };
    let small = |line| text(line).size(13).wrapping(text::Wrapping::WordOrGlyph);
    let comics = small(config::short(&app.config.output_path())).into();
    let comics = line("Comics", "Where downloads go. Never cleared from here", theme::muted, comics);
    card(
        "Storage",
        std::iter::once(comics).chain(Item::ALL.map(|item| {
            if app.storage.asking == Some(item) {
                let answers = row![
                    act("Cancel", theme::secondary, Some(Edit::KeepAll)),
                    act("Confirm", theme::primary, Some(Edit::Clear(item))),
                ];
                return line(item.label(), item.question(), theme::warning, answers.spacing(8).into());
            }
            let (any, stored) = app.stored(item);
            let label = if item == Item::Settings { "Reset" } else { "Clear" };
            let control = row![
                column![].push(app.place(item).map(small)).push(small(stored).style(theme::muted)).spacing(3).width(Fill),
                act(label, theme::secondary, any.then_some(Edit::AskClear(item))),
            ];
            line(item.label(), item.hint(), theme::muted, control.spacing(8).align_y(Center).into())
        })),
    )
}
