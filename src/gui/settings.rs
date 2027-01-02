//! The Settings view: a form that is edited apart from the settings in use, checked as it
//! is typed, and applied once it is saved.

use super::browse::Limits;
use super::state::{Action, App, Message};
use super::storage::{self, Target};
use super::{browse, focus, theme};
use crate::archive::Extractor;
use crate::config::{self, AppConfig, Kept, NotifyMode, PageFormat, ThemeName, ViewMode};
use crate::{download, notify, rsync};
use iced::widget::operation::{self, AbsoluteOffset};
use iced::widget::{
    button, column, container, grid, pick_list, responsive, row, scrollable, slider, space, text, text_input, toggler,
};
use iced::{Center, Element, Fill, Font, Shrink, Task, padding, system};
use reqwest::Url;
use std::fmt::{self, Display};
use std::ops::RangeInclusive;
use std::str::FromStr;
use std::time::{Duration, Instant};
use tokio::task::spawn_blocking;

/// How long "Settings saved" is shown
const NOTE_TIME: Duration = Duration::from_secs(4);
/// How long a look at the typed folders may take. A drive that does not answer must not keep the
/// settings from being saved: they may be about to name another one.
const LOOK_TIME: Duration = Duration::from_secs(5);
/// 1 TiB
const MAX_COVER_CACHE_MB: u64 = 1024 * 1024;
/// Below this width, the bar at the bottom has no room for all, as in Browse
const NARROW: f32 = 960.0;
/// The most width of the cards
const COLUMN: f32 = 760.0;
/// Between two cards
pub(super) const GAP: f32 = theme::L;
/// The comic that the preview is about, what ComicVine would say of its series, and how a server
/// may name it: as an archive of its own, and as a zip of pages
const SAMPLE: (&str, (&str, u32), [&str; 2]) = (
    "Saga #1 (2012)",
    ("Saga", 2012),
    ["Saga 001 (2012) (Digital) (Zone-Empire).cbr", "Saga 001 (2012) (Digital) (Zone-Empire).zip"],
);

/// A part of the settings, of which one is shown
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Section {
    Downloads,
    Appearance,
    Integrations,
    Data,
}

impl Section {
    const ALL: [Self; 4] = [Self::Downloads, Self::Appearance, Self::Integrations, Self::Data];

    fn label(self) -> &'static str {
        match self {
            Self::Downloads => "Downloads",
            Self::Appearance => "Appearance",
            Self::Integrations => "Integrations",
            Self::Data => "Data & storage",
        }
    }
}

/// A setting that is typed
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    OutputDir,
    StagingDir,
    Concurrent,
    Segments,
    CoverCache,
    Year,
    MinIssue,
    MaxIssue,
    Dimension,
    Quality,
    VineKey,
    KomgaUrl,
    KomgaKey,
    Destination,
    ExtraArgs,
}

impl Field {
    /// In the order of the enum, which is also the index of their text
    const ALL: [Self; 15] = [
        Self::OutputDir,
        Self::StagingDir,
        Self::Concurrent,
        Self::Segments,
        Self::CoverCache,
        Self::Year,
        Self::MinIssue,
        Self::MaxIssue,
        Self::Dimension,
        Self::Quality,
        Self::VineKey,
        Self::KomgaUrl,
        Self::KomgaKey,
        Self::Destination,
        Self::ExtraArgs,
    ];

    /// Those that name a folder, if what is typed is one of this machine
    const FOLDERS: [Self; 3] = [Self::OutputDir, Self::StagingDir, Self::Destination];

    /// Where it is shown
    fn section(self) -> Section {
        match self {
            Self::OutputDir | Self::StagingDir | Self::Concurrent | Self::Segments | Self::Dimension | Self::Quality => {
                Section::Downloads
            }
            Self::Year | Self::MinIssue | Self::MaxIssue => Section::Appearance,
            Self::VineKey | Self::KomgaUrl | Self::KomgaKey | Self::Destination | Self::ExtraArgs => Section::Integrations,
            Self::CoverCache => Section::Data,
        }
    }

    /// Whether it is short, and so typed beside its label
    fn is_number(self) -> bool {
        use Field::{Concurrent, CoverCache, Dimension, MaxIssue, MinIssue, Quality, Segments, Year};
        matches!(self, Concurrent | Segments | CoverCache | Year | MinIssue | MaxIssue | Dimension | Quality)
    }

    fn is_secret(self) -> bool {
        matches!(self, Self::VineKey | Self::KomgaKey)
    }

    /// Whether the switch it depends on is off, so that it is not shown
    fn is_hidden(self, draft: &AppConfig) -> bool {
        matches!(self, Self::Dimension | Self::Quality) && !draft.optimize_images
    }

    fn read(self, config: &AppConfig) -> String {
        let number = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_default();
        match self {
            Self::OutputDir => config.output_dir.clone(),
            Self::StagingDir => config.staging_dir.clone(),
            Self::Concurrent => config.max_concurrent_downloads.to_string(),
            Self::Segments => config.download_segments.to_string(),
            Self::CoverCache => config.max_cover_cache_mb.to_string(),
            Self::Year => number(config.date),
            Self::MinIssue => number(config.min),
            Self::MaxIssue => number(config.max),
            Self::Dimension => config.optimize_max_dimension.to_string(),
            Self::Quality => config.optimize_quality.to_string(),
            Self::VineKey => config.comicvine_api_key.clone(),
            Self::KomgaUrl => config.komga_url.clone().unwrap_or_default(),
            Self::KomgaKey => config.komga_api_key.clone().unwrap_or_default(),
            Self::Destination => config.rsync_destination.clone(),
            Self::ExtraArgs => config.rsync_extra_args.clone(),
        }
    }

    /// Put `typed` into `config`, or say what is wrong with it. That is shown, so it must
    /// not repeat what was typed.
    fn write(self, config: &mut AppConfig, typed: &str) -> Result<(), String> {
        let typed = typed.trim();
        let some = || (!typed.is_empty()).then(|| typed.to_string());
        match self {
            Self::OutputDir => config.output_dir = directory(typed)?,
            Self::StagingDir => config.staging_dir = directory(typed)?,
            Self::Concurrent => config.max_concurrent_downloads = number(typed, config::MIN_CONCURRENT..=config::MAX_CONCURRENT)?,
            Self::Segments => config.download_segments = number(typed, config::MIN_SEGMENTS..=config::MAX_SEGMENTS)?,
            Self::CoverCache => config.max_cover_cache_mb = number(typed, 0..=MAX_COVER_CACHE_MB)?,
            Self::Year => config.date = some().map(|n| number(&n, 1900..=2100)).transpose()?,
            Self::MinIssue => config.min = some().map(|n| number(&n, 0..=999_999)).transpose()?,
            Self::MaxIssue => {
                config.max = some().map(|n| number(&n, 0..=999_999)).transpose()?;
                if config.max.is_some_and(|max| config.min.is_some_and(|min| min > max)) {
                    return Err("Lower than the lowest issue".into());
                }
            }
            Self::Dimension => config.optimize_max_dimension = number(typed, config::MIN_DIMENSION..=config::MAX_DIMENSION)?,
            Self::Quality => config.optimize_quality = number(typed, config::MIN_QUALITY..=config::MAX_QUALITY)?,
            Self::VineKey => config.comicvine_api_key = typed.into(),
            Self::KomgaUrl => {
                if !typed.is_empty() && !is_server(typed) {
                    return Err("Not an address like http://nas:25600".into());
                }
                config.komga_url = some();
            }
            Self::KomgaKey => {
                // It is sent in a header
                if !typed.bytes().all(|b| b.is_ascii_graphic()) {
                    return Err("An API key has only letters, digits and signs".into());
                }
                config.komga_api_key = some();
            }
            Self::Destination => {
                if rsync::is_local(typed) && directory(typed).is_err() {
                    return Err("Neither host:path nor a directory that starts with / or ~/".into());
                }
                config.rsync_destination = typed.into();
            }
            Self::ExtraArgs => {
                rsync::split_args(typed).map_err(|_| "A quote is not closed, or a backslash is last")?;
                config.rsync_extra_args = typed.into();
            }
        }
        Ok(())
    }
}

fn number<T: FromStr + PartialOrd + Display>(typed: &str, range: RangeInclusive<T>) -> Result<T, String> {
    let found = typed.parse().ok().filter(|n| range.contains(n));
    found.ok_or_else(|| format!("Not a number from {} to {}", range.start(), range.end()))
}

/// Blank, or a full path. Whether it can be a directory is up to [`look`].
fn directory(typed: &str) -> Result<String, String> {
    let path = config::shellexpand(typed);
    if !typed.is_empty() && !path.is_absolute() {
        return Err("Must start with / or ~/".into());
    }
    Ok(typed.into())
}

/// What keeps these folders from being there or being made. Asks the file system, so it may block
/// for as long as a drive takes to wake up.
pub fn look(folders: Vec<(Field, String)>) -> Vec<(Field, String)> {
    let wrong = |typed: &str| {
        let path = config::shellexpand(typed);
        let there = path.ancestors().find(|p| p.exists()).filter(|p| !p.is_dir())?;
        Some(format!("{} is not a directory", config::short(there)))
    };
    folders.into_iter().filter_map(|(field, typed)| Some((field, wrong(&typed)?))).collect()
}

/// The looks at the folders that are typed in the form
#[derive(Default)]
pub struct Folders {
    /// Counts them. Only the answer to the last one counts.
    pub(super) asked: u64,
    /// One runs. The next one waits for it, so that they do not pile up if a drive never answers.
    pub(super) looking: bool,
    /// The settings are to be saved if it finds nothing wrong
    saving: bool,
}

/// Whether paths can be put after `url`
fn is_server(url: &str) -> bool {
    Url::parse(url)
        .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host() && u.query().is_none() && u.fragment().is_none())
}

/// Flips a switch, or picks one of several
type Set = fn(&mut AppConfig);

/// The choices for notifications, which are two settings in the file: a label, when to notify if at all, and what picks it
pub const NOTIFY: [(&str, Option<NotifyMode>, Set); 3] = [
    ("Off", None, |c| c.notifications = false),
    ("All done", Some(NotifyMode::QueueComplete), |c| {
        (c.notifications, c.notify_mode) = (true, NotifyMode::QueueComplete);
    }),
    ("For each", Some(NotifyMode::PerDownload), |c| (c.notifications, c.notify_mode) = (true, NotifyMode::PerDownload)),
];

/// What the user does in the form
#[derive(Clone)]
pub enum Edit {
    Type(Field, String),
    Set(Set),
    /// Shown at once, but like the others kept only once saved
    Theme(ThemeName),
    /// The same for how fast a touchpad scrolls
    TouchpadSpeed(f64),
    /// The most columns of covers, and how many rows are to be on screen. Shown and saved at once.
    Columns(Option<usize>),
    Rows(Option<usize>),
    /// Show a secret, or hide it again
    Reveal(Field),
    Save,
    Discard,
    /// Ask whether to clear something stored, or to reset the settings
    AskClear(Target),
    /// The answer that nothing is to be cleared
    KeepAll,
    Clear(Target),
}

/// Leaves out what was typed, as it may be a key
impl fmt::Debug for Edit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Edit")
    }
}

pub struct SettingsForm {
    /// What was switched and picked. Of the typed settings, it has the saved ones.
    draft: AppConfig,
    /// What was typed, by [`Field`]
    typed: [String; Field::ALL.len()],
    /// The draft with all that was typed; to be used only without `errors`
    whole: AppConfig,
    pub errors: Vec<(Field, String)>,
    /// What the last look said of the folders, as far as they were not edited since
    wrong: Vec<(Field, String)>,
    dirty: bool,
    revealed: Vec<Field>,
    /// How saving went, with an id
    pub note: Option<(u64, Result<String, String>)>,
}

impl SettingsForm {
    pub fn new(config: &AppConfig) -> Self {
        let mut form = Self {
            draft: config.clone(),
            typed: Field::ALL.map(|field| field.read(config)),
            whole: config.clone(),
            errors: Vec::new(),
            wrong: Vec::new(),
            dirty: false,
            revealed: Vec::new(),
            note: None,
        };
        form.check(config);
        form
    }

    /// Compare with the `saved` settings, and look for mistakes
    fn check(&mut self, saved: &AppConfig) {
        self.dirty = self.draft != *saved;
        self.whole = self.draft.clone();
        self.errors.clear();
        for field in Field::ALL {
            let typed = &self.typed[field as usize];
            let written = field.write(&mut self.whole, typed);
            let wrong = || self.wrong.iter().find(|(f, _)| *f == field).map_or(Ok(()), |(_, why)| Err(why.clone()));
            let written = written.and_then(|()| wrong());
            // Nobody sees what is wrong there, so its saved value stays and nothing is held up
            if written.is_err() && field.is_hidden(&self.draft) {
                continue;
            }
            self.dirty |= field.read(saved) != *typed;
            if let Err(why) = written {
                self.errors.push((field, why));
            }
        }
    }

    /// The picked speed limit in KiB per second, 0 for none
    pub fn speed_limit(&self) -> u64 {
        self.draft.speed_limit_kib
    }

    /// The folders of this machine that are typed
    pub(super) fn folders(&self) -> Vec<(Field, String)> {
        let typed = Field::FOLDERS.map(|field| (field, self.typed[field as usize].trim().to_string()));
        let here = |(field, typed): &(Field, String)| {
            !typed.is_empty() && (*field != Field::Destination || rsync::is_local(typed)) && directory(typed).is_ok()
        };
        typed.into_iter().filter(here).collect()
    }

    /// The one picked, saved or not
    pub fn theme(&self) -> ThemeName {
        self.draft.theme
    }

    /// The one picked, saved or not
    pub fn touchpad_speed(&self) -> f64 {
        self.draft.touchpad_scroll_speed
    }

    /// Those picked, saved or not
    pub fn limits(&self) -> Limits {
        Limits::of(&self.draft)
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn can_save(&self) -> bool {
        self.dirty && self.errors.is_empty()
    }

    fn is_masked(&self, field: Field) -> bool {
        field.is_secret() && !self.revealed.contains(&field)
    }

    /// The view is left: what was typed stays, but no secret is on screen on the way back
    pub fn leave(&mut self) {
        self.revealed.clear();
    }

    pub fn end_note(&mut self, id: u64) {
        self.note.take_if(|(own, _)| *own == id);
    }
}

impl App {
    pub fn edit_settings(&mut self, edit: Edit) -> Task<Message> {
        let form = &mut self.settings;
        let (before, folders) = (form.theme(), form.folders());
        let mut look = false;
        let mut asked = None;
        if !matches!(edit, Edit::Reveal(_)) {
            form.note = None;
            // Those are saved on their own, which must not take back a save of the rest
            self.folders.saving &= matches!(edit, Edit::Columns(_) | Edit::Rows(_));
            asked = self.storage.asking.take();
        }
        match edit {
            Edit::Type(field, value) => {
                form.typed[field as usize] = value;
                form.wrong.retain(|(f, _)| *f != field);
            }
            Edit::Set(set) => {
                set(&mut form.draft);
                if !form.draft.notifications {
                    // One that was picked before "Off" shows nowhere, so it must not be saved
                    form.draft.notify_mode = self.config.notify_mode;
                }
            }
            Edit::Theme(theme) => form.draft.theme = theme,
            // The steps of the slider are not exact
            Edit::TouchpadSpeed(speed) => form.draft.touchpad_scroll_speed = (speed * 10.0).round() / 10.0,
            Edit::Columns(most) => {
                form.draft.grid_max_columns = most;
                return self.save_limits();
            }
            Edit::Rows(rows) => {
                form.draft.grid_visible_rows = rows;
                return self.save_limits();
            }
            Edit::Reveal(field) if form.is_masked(field) => form.revealed.push(field),
            Edit::Reveal(field) => form.revealed.retain(|f| *f != field),
            Edit::Save => return self.save_settings(),
            Edit::Discard => (*form, look) = (SettingsForm::new(&self.config), true),
            Edit::KeepAll => {}
            Edit::AskClear(target) => self.storage.asking = Some((target, Instant::now())),
            Edit::Clear(target) => match asked {
                // The answer comes up where the button was that asks, so a double click there must not be the answer
                Some((_, at)) if at.elapsed() < browse::DOUBLE_CLICK => self.storage.asking = asked,
                Some((of, _)) if of == target => return self.clear_target(target),
                _ => {}
            },
        }
        self.settings.check(&self.config);
        let look = if look || self.settings.folders() != folders { self.look_at_folders() } else { Task::none() };
        if self.settings.theme() == ThemeName::System && before != ThemeName::System {
            // Changes of the desktop went unnoticed until now
            return Task::batch([look, system::theme().map(Message::SystemTheme)]);
        }
        look
    }

    /// Look in the background whether the typed folders can be directories
    pub fn look_at_folders(&mut self) -> Task<Message> {
        self.folders.asked += 1;
        if self.folders.looking { Task::none() } else { self.start_look() }
    }

    fn start_look(&mut self) -> Task<Message> {
        self.folders.looking = true;
        let (asked, typed) = (self.folders.asked, self.settings.folders());
        Task::future(async move {
            let look = tokio::time::timeout(LOOK_TIME, spawn_blocking(move || look(typed))).await;
            Message::Folders { asked, wrong: look.map(Result::unwrap_or_default).unwrap_or_default() }
        })
    }

    /// Take in the answer to a look, unless the folders were edited since
    pub fn looked_at_folders(&mut self, asked: u64, wrong: Vec<(Field, String)>) -> Task<Message> {
        self.folders.looking = false;
        if asked != self.folders.asked {
            return self.start_look();
        }
        self.settings.wrong = wrong;
        self.settings.check(&self.config);
        if !std::mem::take(&mut self.folders.saving) || !self.settings.can_save() {
            return Task::none();
        }
        self.use_settings(self.settings.whole.clone(), "Settings saved")
    }

    /// Save once the folders were looked at again: one may have become a file since
    fn save_settings(&mut self) -> Task<Message> {
        self.settings.check(&self.config);
        if !self.settings.can_save() {
            return Task::none();
        }
        self.folders.saving = true;
        self.look_at_folders()
    }

    /// Save now what waits for a look at the folders, as the app closes
    pub fn save_unchecked(&mut self) {
        if std::mem::take(&mut self.folders.saving)
            && self.settings.can_save()
            && let Some(path) = &self.config_path
        {
            // The window is closing, so it cannot say so
            if let Err(e) = config::save(path, &self.settings.whole, &self.config) {
                super::report(&format!("Settings not saved: {e:#}"));
            }
        }
    }

    /// Write `config` to the file and go on with it, or change nothing. `done` says that it worked.
    pub fn use_settings(&mut self, config: AppConfig, done: &str) -> Task<Message> {
        let kept = match self.write_settings(&config) {
            Ok(kept) => kept,
            Err(why) => return self.tell(Err(why)),
        };
        self.config_warning = None;
        self.settings = SettingsForm::new(&config);
        // An answer that is still to come is about other folders
        self.folders.asked += 1;
        let over = self.tell_saved(kept, done);
        Task::batch([self.reload(config), over])
    }

    fn write_settings(&self, config: &AppConfig) -> Result<Option<Kept>, String> {
        let saved = match &self.config_path {
            Some(path) => config::save(path, config, &self.config).map_err(|e| format!("{e:#}")),
            None => Err("there is no home directory".into()),
        };
        saved.map_err(|why| format!("Settings not saved: {why}"))
    }

    /// Save `config`, which differs from the settings in use by what was just picked, without what else
    /// was edited. If the file could not be read or written, that is an unsaved change like any other.
    fn save_alone(&mut self, config: AppConfig, done: &str) -> Result<Task<Message>, String> {
        if self.config_warning.is_some() || config == self.config {
            return Ok(Task::none());
        }
        let kept = self.write_settings(&config)?;
        self.config = config;
        Ok(self.tell_saved(kept, done))
    }

    /// Save the limits of the grid that were picked
    fn save_limits(&mut self) -> Task<Message> {
        let Limits { columns, rows } = self.settings.limits();
        let config = AppConfig { grid_max_columns: columns, grid_visible_rows: rows, ..self.config.clone() };
        let told = self.save_alone(config, "Grid limits saved").unwrap_or_else(|why| self.tell(Err(why)));
        self.settings.check(&self.config);
        told
    }

    /// Go on with this limit, and save it. An error is shown in Downloads, where it was picked.
    pub fn save_speed_limit(&mut self, kib: u64) -> Task<Message> {
        self.settings.draft.speed_limit_kib = kib;
        self.speed_limit.set(self.settings.draft.speed_limit());
        let config = AppConfig { speed_limit_kib: kib, ..self.config.clone() };
        let told = self.save_alone(config, "Speed limit saved").unwrap_or_else(|why| {
            self.error = Some(why);
            Task::none()
        });
        self.settings.check(&self.config);
        told
    }

    fn tell_saved(&mut self, kept: Option<Kept>, done: &str) -> Task<Message> {
        match kept {
            // Longer to read, so it stays until the next change
            Some(kept) => {
                let was = if kept.broken {
                    "The old file was broken, and"
                } else {
                    "The file was changed outside baxter; that version"
                };
                let note = format!("{done}. {was} is kept as {}", config::short(&kept.path));
                self.settings.note = Some((self.next_id(), Ok(note)));
                Task::none()
            }
            None => self.tell(Ok(done.into())),
        }
    }

    /// Show how something went: for a while, or if it failed until the next change
    pub fn tell(&mut self, note: Result<String, String>) -> Task<Message> {
        let (id, ok) = (self.next_id(), note.is_ok());
        self.settings.note = Some((id, note));
        if !ok {
            return Task::none();
        }
        Task::future(async move {
            tokio::time::sleep(NOTE_TIME).await;
            Message::SettingsNoteOver(id)
        })
    }
}

impl App {
    /// Show this part of the settings. What was edited stays, also in the others.
    pub fn show_section(&mut self, section: Section) -> Task<Message> {
        self.settings.leave();
        self.storage.asking = None;
        self.section = section;
        operation::scroll_to(focus::SETTINGS, AbsoluteOffset { x: 0.0, y: 0.0 })
    }
}

pub fn view(app: &App) -> Element<'_, Action> {
    responsive(|size| {
        let form = &app.settings;
        let cards = match app.section {
            Section::Downloads => downloads(app, form),
            Section::Appearance => appearance(app, form),
            Section::Integrations => integrations(form, app.has_rsync),
            Section::Data => storage::view(app, form),
        };
        // As wide as the cards, so that both start at the same edge
        let centered = |content| container(container(content).max_width(COLUMN)).center_x(Fill);
        let tabs = centered(sections(app.section, form)).padding([theme::M, theme::XL]);
        let cards = centered(cards).padding(padding::horizontal(theme::XL).bottom(theme::M));
        let cards = scrollable(cards).id(focus::SETTINGS).width(Fill).height(Fill);
        // Always there, as the cards would lose their scroll position if they changed places
        let note = match &form.note {
            Some((_, Ok(note))) => {
                container(text(note).size(theme::BODY)).padding([theme::S, theme::XL]).style(theme::success_bar)
            }
            Some((_, Err(why))) => container(text(why).size(theme::BODY)).padding([theme::S, theme::XL]).style(theme::error_bar),
            None => container(space()),
        };
        column![tabs, cards, note.width(Fill), status(app, size.width < NARROW)].into()
    })
    .into()
}

/// The parts of the settings, like the feeds of Browse. Those with a mistake are marked, as it
/// keeps all from being saved.
fn sections(shown: Section, form: &SettingsForm) -> Element<'_, Action> {
    let tabs = Section::ALL.map(|section| {
        let wrong = form.errors.iter().filter(|(field, _)| field.section() == section).count();
        let mark = (wrong > 0).then(|| container(text(wrong).size(theme::CAPTION)).padding(theme::BADGE).style(theme::mistakes));
        let label = row![text(section.label()).size(theme::BODY)].push(mark).spacing(theme::S).align_y(Center);
        button(label).padding(theme::CONTROL).style(theme::tab(section == shown)).on_press(Action::Section(section)).into()
    });
    row(tabs).spacing(theme::XS).width(Fill).into()
}

/// The version, whether all is saved, and what to do if not. It is like the one of Browse.
fn status(app: &App, narrow: bool) -> Element<'_, Action> {
    let form = &app.settings;
    let small = |label, style: fn(&iced::Theme, button::Status) -> button::Style| {
        button(text(label).size(theme::LABEL)).padding(theme::CONTROL).style(style)
    };
    let (state, ink): (String, theme::Ink) = match form.errors.len() {
        0 if app.folders.saving => ("Checking the folders…".into(), text::default),
        0 if form.dirty && narrow => ("Unsaved changes".into(), text::default),
        0 if form.dirty => ("Unsaved changes. Queued downloads keep their settings.".into(), text::default),
        0 if app.config_warning.is_some() => ("Default settings in use".into(), theme::warning),
        0 => ("No unsaved changes".into(), theme::muted),
        1 => ("1 setting has to be corrected".into(), theme::danger),
        n => (format!("{n} settings have to be corrected"), theme::danger),
    };
    let state = text(state).size(theme::LABEL).wrapping(text::Wrapping::None).style(ink);
    let version =
        text(super::NAME_AND_VERSION).size(theme::LABEL).wrapping(text::Wrapping::None).style(theme::on_card(form.dirty));
    let folder = app.config_path.as_ref().and_then(|path| path.parent());
    let bar = row![]
        // Where there is no room for all
        .push((!(narrow && form.dirty)).then_some(version))
        .push(container(state).center_x(Fill).clip(true))
        .push(form.dirty.then(|| small("Discard", theme::secondary).on_press(Action::Settings(Edit::Discard))))
        .push(
            form.dirty
                .then(|| small("Save", theme::primary).on_press_maybe(form.can_save().then_some(Action::Settings(Edit::Save)))),
        )
        .push(folder.map(|folder| small("Show config folder", theme::secondary).on_press(Action::OpenFolder(folder.into()))));
    let bar = container(bar.spacing(theme::M).height(30).align_y(Center))
        .padding([theme::XS, theme::XL])
        .style(theme::dock(form.dirty));
    column![theme::line(), bar].into()
}

fn downloads<'a>(app: &'a App, form: &'a SettingsForm) -> Element<'a, Action> {
    let draft = &form.draft;
    let converts = match app.extractor {
        Some(Extractor::Unrar) => "With unrar, which is installed",
        Some(Extractor::SevenZip) => "With 7z, which is installed",
        Some(Extractor::Bsdtar) => "With bsdtar, which is installed",
        None => "Needs unrar, 7z or bsdtar. None was found when baxter started",
    };
    let has_vine = app.comicvine.enabled(&form.whole).is_some();
    let series = match has_vine {
        true => "Save to Title (Year); goes before the next one",
        false => "Save to Title (Year). Does nothing until ComicVine is on, with a key",
    };
    let notifications = || {
        choice(
            "Notifications",
            "Say when downloads are done",
            NOTIFY.map(|(label, mode, pick)| (label, mode == draft.notifications.then_some(draft.notify_mode), pick)),
        )
    };
    let folders = card(
        "Folders",
        [
            typed(form, Field::OutputDir, "Download directory", "Blank is ~/Downloads/Comics", ""),
            typed(form, Field::StagingDir, "Staging directory", "Blank is in the cache directory", ""),
            switch("Local staging", "Work in the staging directory, then move the result", draft.use_local_staging, |c| {
                c.use_local_staging ^= true;
            }),
        ],
    );
    let pipeline = card(
        "Pipeline",
        [
            switch("Clean file names", "Remove release tags such as (Digital)", draft.clean_filenames, |c| {
                c.clean_filenames ^= true
            }),
            switch("Unpack .zip packs", "A .zip of pages becomes a .cbz. Off keeps every .zip", draft.auto_unzip, |c| {
                c.auto_unzip ^= true
            }),
            switch("Convert .cbr to .cbz", converts, draft.convert_cbr, |c| c.convert_cbr ^= true),
            switch("Series folders from ComicVine", series, draft.organize_series_folders, |c| c.organize_series_folders ^= true),
            switch("Group by series", "Save to a folder named after the series in the title", draft.group_by_series, |c| {
                c.group_by_series ^= true;
            }),
            preview(&form.whole, app.extractor, has_vine),
        ],
    );
    let checks = card(
        "Checks & pages",
        [
            switch(
                "Verify archives",
                "Decode every page. A bad comic fails, or is named if others of its pack are good",
                draft.verify_archives,
                |c| c.verify_archives ^= true,
            ),
            switch("Strip junk files", "Remove __MACOSX, Thumbs.db and the like from .cbz files", draft.strip_junk_files, |c| {
                c.strip_junk_files ^= true;
            }),
            optimize(form),
        ],
    );
    let queue = card(
        "Queue",
        [
            typed(form, Field::Concurrent, "Parallel downloads", "From 1 to 5; the others wait", ""),
            typed(
                form,
                Field::Segments,
                "Connections per download",
                "From 1 to 8, for large files. 1 is a single stream. Applies to running downloads too",
                "",
            ),
        ]
        .into_iter()
        .chain(notify::SUPPORTED.then(notifications))
        .chain([switch(
            "Confirm before closing",
            "Ask before closing during active downloads or sync",
            draft.confirm_close_active,
            |c| c.confirm_close_active ^= true,
        )]),
    );
    column![folders, pipeline, checks, queue].spacing(GAP).into()
}

fn optimize(form: &SettingsForm) -> Element<'_, Action> {
    let draft = &form.draft;
    with_parts(
        switch("Optimize images", "Scale down and re-encode the pages of .cbz files", draft.optimize_images, |c| {
            c.optimize_images ^= true;
        }),
        draft.optimize_images,
        [
            choice(
                "Page format",
                "For optimized pages",
                [
                    ("JPEG", draft.optimize_format == PageFormat::Jpeg, |c| c.optimize_format = PageFormat::Jpeg),
                    ("WebP", draft.optimize_format == PageFormat::Webp, |c| c.optimize_format = PageFormat::Webp),
                ],
            ),
            typed(form, Field::Dimension, "Longest side", "Of optimized pages, in pixels, from 512 to 8192", ""),
            typed(form, Field::Quality, "Quality", "Of optimized pages, from 50 to 98", ""),
        ],
    )
}

/// Where the sample would be saved with the settings as they are being edited
fn preview<'a>(config: &AppConfig, extractor: Option<Extractor>, has_vine: bool) -> Element<'a, Action> {
    let (title, found, names) = SAMPLE;
    let found = has_vine.then_some(found);
    let mono = |line: String| text(line).size(theme::CAPTION).font(Font::MONOSPACE).wrapping(text::Wrapping::WordOrGlyph);
    let lines = names.map(|name| {
        let path = config::short(&download::preview(config, extractor, found, title, name));
        column![mono(name.into()).style(theme::muted), mono(path).style(theme::accent)].spacing(theme::XXS).into()
    });
    let label = text("Example: what a server calls a file, and where it is saved").size(theme::CAPTION).style(theme::muted);
    container(column![label].extend(lines).spacing(theme::S)).padding(theme::M).width(Fill).style(theme::inset).into()
}

fn appearance<'a>(app: &'a App, form: &'a SettingsForm) -> Element<'a, Action> {
    let draft = &form.draft;
    let swatches = ThemeName::ALL.map(|name| {
        let label = text(name.label()).size(theme::LABEL).wrapping(text::Wrapping::None);
        let swatch = column![label, theme::dots(theme::resolve(name, app.system))].spacing(theme::S);
        let pick = Action::Settings(Edit::Theme(name));
        button(swatch)
            .width(Fill)
            .padding([theme::S, theme::S])
            .style(theme::card(false, name == draft.theme))
            .on_press(pick)
            .into()
    });
    let themes = card(
        "Theme",
        [
            text("Shown at once, kept once saved. System follows the desktop").size(theme::CAPTION).style(theme::muted).into(),
            grid(swatches).columns(4).spacing(theme::S).height(Shrink).into(),
        ],
    );
    let covers = card(
        "Browse grid",
        [
            limit(
                "Max columns",
                "Of covers. Auto fills the width. Saved at once",
                config::MIN_COLUMNS..=config::MAX_COLUMNS,
                draft.grid_max_columns,
                Edit::Columns,
            ),
            limit(
                "Visible rows",
                "Covers shrink to fit them, down to a least size. Saved at once",
                config::MIN_ROWS..=config::MAX_ROWS,
                draft.grid_visible_rows,
                Edit::Rows,
            ),
        ],
    );
    let speed = draft.touchpad_scroll_speed;
    let bounds = config::MIN_TOUCHPAD_SPEED..=config::MAX_TOUCHPAD_SPEED;
    let speeds = slider(bounds, speed, |speed| Action::Settings(Edit::TouchpadSpeed(speed))).step(0.1).width(180);
    let scrolling = card(
        "Scrolling",
        [line(
            "Touchpad speed",
            "Not for a mouse wheel, nor on X11 and Windows. Try it here; kept once saved",
            theme::muted,
            row![speeds, text(format!("{speed}x")).size(theme::BODY).width(40)].spacing(theme::M).align_y(Center).into(),
        )],
    );
    let start = card(
        "Browse at the start",
        [
            choice(
                "Default view",
                "How results are shown at first",
                [
                    ("Scroll", draft.view == ViewMode::Scroll, |c| c.view = ViewMode::Scroll),
                    ("Grid", draft.view == ViewMode::Grid, |c| c.view = ViewMode::Grid),
                    ("List", draft.view == ViewMode::List, |c| c.view = ViewMode::List),
                ],
            ),
            typed(form, Field::Year, "Filter: from year", "Only comics from this year on", "Any"),
            typed(form, Field::MinIssue, "Filter: lowest issue", "Only issues from this number on", "Any"),
            typed(form, Field::MaxIssue, "Filter: highest issue", "Only issues up to this number", "Any"),
        ],
    );
    column![themes, covers, scrolling, start].spacing(GAP).into()
}

fn integrations(form: &SettingsForm, has_rsync: bool) -> Element<'_, Action> {
    let draft = &form.draft;
    let destination = match has_rsync {
        true => "Where Sync sends downloads; blank is off",
        false => "Needs rsync, which was not found when baxter started",
    };
    let vine = card_with(
        in_file("ComicVine"),
        [
            switch("Look comics up", "Experimental. Needs an API key", draft.comicvine_enabled, |c| c.comicvine_enabled ^= true),
            typed(form, Field::VineKey, "API key", "Blank uses COMICVINE_API_KEY from the environment", ""),
            switch("Embed ComicInfo.xml", "Tag .cbz files that have none. Needs ComicVine", draft.embed_comicinfo_xml, |c| {
                c.embed_comicinfo_xml ^= true;
            }),
        ],
    );
    let komga = card_with(
        in_file("Komga"),
        [
            typed(form, Field::KomgaUrl, "Address", "Its books are marked as owned. Needs a key too", "http://nas:25600"),
            typed(form, Field::KomgaKey, "API key", "From the account settings of Komga", ""),
        ],
    );
    let rsync = card(
        "Rsync",
        [
            typed(form, Field::Destination, "Destination", destination, "host:path or /directory"),
            switch("Sync by itself", "Send each download as it completes", draft.rsync_auto_sync, |c| c.rsync_auto_sync ^= true),
            line(
                "Delete local files after sync",
                "Warning: this removes each comic from this computer once it is synced. The copy at the destination is then the only one.",
                theme::warning,
                toggler(draft.rsync_delete_local)
                    .on_toggle(|_| Action::Settings(Edit::Set(|c| c.rsync_delete_local ^= true)))
                    .into(),
            ),
            typed(form, Field::ExtraArgs, "Extra arguments", "For rsync, quoted as for a shell", "--bwlimit=2000"),
        ],
    );
    column![vine, komga, rsync].spacing(GAP).into()
}

/// The title of a card whose key is written to the file
fn in_file<'a>(title: &'a str) -> Element<'a, Action> {
    let saved = text("Saved in config.toml").size(theme::CAPTION).style(theme::muted);
    row![text(title).size(theme::HEADING).style(theme::accent).width(Fill), saved].spacing(theme::S).align_y(Center).into()
}

fn card<'a>(title: &'a str, lines: impl IntoIterator<Item = Element<'a, Action>>) -> Element<'a, Action> {
    card_with(text(title).size(theme::HEADING).style(theme::accent).into(), lines)
}

/// A card with more than a title at its top
pub(super) fn card_with<'a>(
    header: Element<'a, Action>,
    lines: impl IntoIterator<Item = Element<'a, Action>>,
) -> Element<'a, Action> {
    container(column![header, column(lines).spacing(theme::L)].spacing(theme::L))
        .padding(theme::L)
        .width(Fill)
        .style(theme::panel)
        .into()
}

fn about<'a>(label: &'a str, hint: &'a str, ink: theme::Ink) -> Element<'a, Action> {
    column![text(label).size(theme::BODY), text(hint).size(theme::CAPTION).style(ink)].spacing(theme::XS).width(Fill).into()
}

/// What a setting is, and what changes it
fn line<'a>(label: &'a str, hint: &'a str, ink: theme::Ink, control: Element<'a, Action>) -> Element<'a, Action> {
    row![about(label, hint, ink), control].spacing(theme::XL).align_y(Center).into()
}

fn switch<'a>(label: &'a str, hint: &'a str, on: bool, flip: Set) -> Element<'a, Action> {
    let control = toggler(on).on_toggle(move |_| Action::Settings(Edit::Set(flip)));
    line(label, hint, theme::muted, control.into())
}

/// A switch, and below it what matters only while it is on
fn with_parts<'a, const N: usize>(switch: Element<'a, Action>, on: bool, parts: [Element<'a, Action>; N]) -> Element<'a, Action> {
    column![switch].extend(parts.into_iter().filter(|_| on)).spacing(theme::L).into()
}

/// Each option has a label, whether it is picked, and what picks it
fn choice<'a, const N: usize>(label: &'a str, hint: &'a str, options: [(&'a str, bool, Set); N]) -> Element<'a, Action> {
    let options = options.map(|(label, picked, pick)| {
        let style = theme::nav(picked);
        button(text(label).size(theme::LABEL))
            .padding(theme::CONTROL)
            .style(style)
            .on_press(Action::Settings(Edit::Set(pick)))
            .into()
    });
    line(label, hint, theme::muted, row(options).spacing(theme::XXS).into())
}

/// A number to pick, or that there is none
#[derive(Clone, PartialEq)]
struct Limit(Option<usize>);

impl Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(limit) => limit.fmt(f),
            None => f.write_str("Auto"),
        }
    }
}

fn limit<'a>(
    label: &'a str,
    hint: &'a str,
    range: RangeInclusive<usize>,
    picked: Option<usize>,
    pick: fn(Option<usize>) -> Edit,
) -> Element<'a, Action> {
    let all: Vec<_> = std::iter::once(None).chain(range.map(Some)).map(Limit).collect();
    let list = pick_list(all, Some(Limit(picked)), move |limit| Action::Settings(pick(limit.0)))
        .style(theme::picker)
        .menu_style(theme::picker_menu)
        .padding(theme::CONTROL)
        .text_size(theme::BODY)
        .width(100);
    line(label, hint, theme::muted, list.into())
}

pub(super) fn typed<'a>(
    form: &'a SettingsForm,
    field: Field,
    label: &'a str,
    hint: &'a str,
    example: &str,
) -> Element<'a, Action> {
    let masked = form.is_masked(field);
    let error = form.errors.iter().find(|(f, _)| *f == field).map(|(_, why)| text(why).size(theme::CAPTION).style(theme::danger));
    let input = text_input(example, &form.typed[field as usize])
        .on_input(move |value| Action::Settings(Edit::Type(field, value)))
        .secure(masked)
        .style(theme::input)
        .padding(theme::CONTROL)
        .size(theme::BODY);
    if field.is_number() {
        let line = line(label, hint, theme::muted, input.width(100).into());
        return column![line].push(error).spacing(theme::XS).into();
    }
    let input = if Field::FOLDERS.contains(&field) { input.font(Font::MONOSPACE).size(theme::LABEL) } else { input };
    let beside = |label, action| {
        button(text(label).size(theme::LABEL)).padding(theme::CONTROL).style(theme::secondary).on_press_maybe(action)
    };
    let reveal =
        field.is_secret().then(|| beside(if masked { "Show" } else { "Hide" }, Some(Action::Settings(Edit::Reveal(field)))));
    let folder = match field {
        Field::OutputDir => Some(form.whole.output_path()),
        Field::StagingDir => Some(form.whole.staging_root()),
        _ => None,
    };
    let open = folder.map(|folder| beside("Show folder", error.is_none().then_some(Action::OpenFolder(folder))));
    let input = row![input].push(reveal).push(open).spacing(theme::S).align_y(Center);
    column![about(label, hint, theme::muted), input].push(error).spacing(theme::S).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::widget::Tree;

    /// How many widgets there are, at any depth
    fn widgets(card: Element<'_, Action>) -> usize {
        fn count(tree: &Tree) -> usize {
            1 + tree.children.iter().map(count).sum::<usize>()
        }
        count(&Tree::new(&card))
    }

    #[test]
    fn parts_of_a_switch_show_only_while_it_is_on() {
        let form = |optimize_images| SettingsForm::new(&AppConfig { optimize_images, ..AppConfig::default() });
        let (off, on) = (form(false), form(true));
        assert!(widgets(optimize(&off)) < widgets(optimize(&on)));
        for field in Field::ALL {
            assert_eq!(field.is_hidden(&off.draft), matches!(field, Field::Dimension | Field::Quality), "{field:?}");
            assert!(!field.is_hidden(&on.draft), "{field:?}");
        }
    }
}
