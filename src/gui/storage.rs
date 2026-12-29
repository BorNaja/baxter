//! The part of the settings that says what baxter stores, and clears it. Each is asked about
//! first, and looked at in the background: a drive that sleeps must not hold up the window.

use super::settings::{Edit, card_with, line};
use super::state::{Action, App, Message};
use super::theme;
use crate::config::{self, AppConfig};
use crate::download::size;
use crate::storage::{Store, Usage};
use iced::advanced::widget::{Operation, Tree};
use iced::advanced::{Clipboard, Layout, Renderer as _, Shell, Widget, layout, mouse, renderer};
use iced::widget::{button, column, row, text};
use iced::{Alignment, Center, Element, Event, Fill, Length, Pixels, Rectangle, Renderer, Size, Task, Theme, Vector};
use std::collections::HashSet;
use std::time::Instant;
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

    /// Those that are cleared together
    fn swept() -> impl Iterator<Item = Self> {
        Self::ALL.into_iter().filter(|item| *item != Self::Settings)
    }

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

/// What a button clears
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    One(Item),
    /// All but the settings
    All,
}

/// Everything that [`Target::All`] still has to delete
pub struct Sweep {
    pub(super) stores: Vec<(Item, Store)>,
    /// What went wrong so far
    failed: Vec<String>,
}

impl Sweep {
    /// Delete all of it, which may block. One that fails does not keep the others.
    pub fn run(mut self) -> Result<u64, String> {
        let mut bytes = 0;
        for (item, store) in self.stores {
            match store.clear() {
                Ok(gone) => bytes += gone.bytes,
                Err(why) => self.failed.push(format!("{}: {why}", item.label())),
            }
        }
        if self.failed.is_empty() { Ok(bytes) } else { Err(self.failed.join(". ")) }
    }
}

#[derive(Default)]
pub struct Storage {
    /// By [`Item`]; None while it is not known
    usage: [Option<Usage>; Item::ALL.len()],
    /// Only the answer to the last request counts
    requests: [u64; Item::ALL.len()],
    /// The user is asked whether to clear it, since then
    pub asking: Option<(Target, Instant)>,
}

impl App {
    /// Where an item is, unless it is not in files of its own
    fn store(&self, item: Item) -> Option<Store> {
        match item {
            Item::Covers => self.covers.disk().map(Store::Cache),
            Item::ComicVine => self.comicvine.cache.clone().map(Store::Cache),
            // A look locks them, and the clean-up at the start would pass over what it is to save
            Item::Leftovers if self.recovery.is_some() => None,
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
    pub(super) fn measure(&mut self, item: Item) -> Task<Message> {
        if item == Item::Leftovers && self.recovery.is_some() {
            // Once that is done
            self.storage.usage[item as usize] = None;
            return Task::none();
        }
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

    /// Whether there is anything that [`Target::All`] clears, as far as is known
    pub(super) fn any_stored(&self) -> bool {
        Item::swept().any(|item| self.stored(item).0)
    }

    /// Clear what the user confirmed
    pub fn clear_target(&mut self, target: Target) -> Task<Message> {
        match target {
            Target::One(item) => self.clear_stored(item),
            Target::All => {
                let sweep = self.sweep();
                Task::future(async move {
                    let result = spawn_blocking(move || sweep.run()).await.unwrap_or_else(|e| Err(e.to_string()));
                    Message::ClearedAll(result)
                })
            }
        }
    }

    /// Clear what is in memory of everything but the settings. The rest is for the background.
    pub(super) fn sweep(&mut self) -> Sweep {
        // Before the history is cleared, as its entries protect what is in staging
        let mut stores: Vec<_> = Item::swept().filter_map(|item| Some((item, self.store(item)?))).collect();
        // First, as a save of the settings may make a new one while the others are deleted
        stores.sort_by_key(|(item, _)| *item != Item::Backups);
        let failed = self.forget_ended().err().into_iter().collect();
        self.comicvine.forget();
        for (item, _) in &stores {
            // A look that is under way would tell of what is gone
            (self.storage.requests[*item as usize], self.storage.usage[*item as usize]) = (self.next_id(), None);
        }
        Sweep { stores, failed }
    }

    pub fn cleared_all(&mut self, result: Result<u64, String>) -> Task<Message> {
        let note = result.map(|bytes| format!("Storage cleared, {} deleted", size(bytes)));
        let looks = Task::batch(Item::swept().map(|item| self.measure(item)));
        Task::batch([self.tell(note), looks])
    }

    /// Forget the ended downloads
    fn forget_ended(&mut self) -> Result<(), String> {
        let ended = self.ended();
        self.history.forget(&ended).map_err(|e| format!("Download history not cleared: {e}"))?;
        self.downloads.retain(|t| !ended.contains(&t.id));
        self.record(&[]);
        Ok(())
    }

    fn clear_stored(&mut self, item: Item) -> Task<Message> {
        match item {
            Item::History => {
                let note = self.forget_ended().map(|()| "Download history cleared".into());
                self.tell(note)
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

/// How high the line of the title and of the buttons is. With whole pixels they have the same center.
const LABEL: Pixels = Pixels(16.0);

/// Before everything is cleared
const QUESTION: &str = "Clear both caches, ended downloads, leftover staging folders and old settings and history files? \
    Ended downloads can then no longer be synced from here. \
    Your comics, settings, kept-* folders, and downloads that are active or can be resumed are not touched.";

pub fn view(app: &App) -> Element<'_, Action> {
    let act = |label, style: fn(&iced::Theme, button::Status) -> button::Style, edit: Option<Edit>| {
        let label = text(label).size(13).line_height(LABEL);
        button(label).padding([6, 12]).style(style).on_press_maybe(edit.map(Action::Settings))
    };
    // Where the button was that asks, so that the pointer is there already
    let answers = |target, confirm| {
        row![act("Cancel", theme::secondary, Some(Edit::KeepAll)), act("Confirm", confirm, Some(Edit::Clear(target))),].spacing(8)
    };
    let asking = app.storage.asking.map(|(target, _)| target);
    let small = |line| text(line).size(13).wrapping(text::Wrapping::WordOrGlyph);

    let asked = asking == Some(Target::All);
    let button = if asked {
        answers(Target::All, theme::destructive)
    } else {
        row![act("Clear all", theme::destructive, app.any_stored().then_some(Edit::AskClear(Target::All)))]
    };
    let title = text("Storage").size(16).line_height(LABEL).style(theme::accent).width(Fill);
    let question = asked.then(|| text(QUESTION).size(12).style(theme::warning));
    let header = Snapped(row![title, button].spacing(8).align_y(Center).into());
    let header = column![Element::new(header)].push(question).spacing(8);

    let comics = small(config::short(&app.config.output_path())).into();
    let comics = line("Comics", "Where downloads go. Never cleared from here", theme::muted, comics);
    let items = Item::ALL.map(|item| {
        let (any, stored) = app.stored(item);
        let target = Target::One(item);
        let (hint, ink, buttons): (_, theme::Ink, _) = if asking == Some(target) {
            (item.question(), theme::warning, answers(target, theme::primary))
        } else {
            let label = if item == Item::Settings { "Reset" } else { "Clear" };
            (item.hint(), theme::muted, row![act(label, theme::secondary, any.then_some(Edit::AskClear(target)))])
        };
        let place = app.place(item);
        // The path may wrap more beside two buttons, which must not move them from under the pointer
        let align = if place.is_some() { Alignment::Start } else { Center };
        let about = column![].push(place.map(small)).push(small(stored).style(theme::muted));
        let control = row![about.spacing(3).width(Fill), buttons].spacing(8).align_y(align);
        line(item.label(), hint, ink, control.into())
    });
    card_with(header.into(), std::iter::once(comics).chain(items))
}

/// Draws its content at whole pixels. Between two of them, iced moves a button to the nearest one
/// but text to the one above, which would then not be centered on each other.
struct Snapped<'a>(Element<'a, Action>);

impl Widget<Action, Theme, Renderer> for Snapped<'_> {
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.0)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.0));
    }

    fn size(&self) -> Size<Length> {
        self.0.as_widget().size()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        self.0.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, operation: &mut dyn Operation) {
        self.0.as_widget_mut().operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Action>,
        viewport: &Rectangle,
    ) {
        self.0.as_widget_mut().update(&mut tree.children[0], event, layout, cursor, renderer, clipboard, shell, viewport);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.0.as_widget().mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let y = layout.bounds().y;
        renderer.with_translation(Vector::new(0.0, y.round() - y), |renderer| {
            self.0.as_widget().draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
        });
    }
}
