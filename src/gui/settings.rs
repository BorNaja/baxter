//! The Settings view: a form that is edited apart from the settings in use, checked as it
//! is typed, and applied once it is saved.

use super::state::{Action, App, Message};
use super::storage::{self, Target};
use super::{browse, focus, theme};
use crate::archive::Extractor;
use crate::config::{self, AppConfig, NotifyMode, PageFormat, ThemeName, ViewMode};
use crate::{notify, rsync};
use iced::widget::{button, column, container, pick_list, responsive, row, scrollable, space, text, text_input, toggler};
use iced::{Center, Element, Fill, FillPortion, Task, system};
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
/// From this width on, the cards are in two columns
const WIDE: f32 = 1120.0;
/// Between two cards
const GAP: f32 = 14.0;

/// A setting that is typed
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    OutputDir,
    StagingDir,
    Concurrent,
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
    const ALL: [Self; 14] = [
        Self::OutputDir,
        Self::StagingDir,
        Self::Concurrent,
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
    /// Show a secret, or hide it again
    Reveal(Field),
    Save,
    Discard,
    AskReset,
    /// The answer to that, or to the next one
    KeepAll,
    Reset,
    /// Ask whether to clear something stored
    AskClear(Target),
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
    /// The user is asked whether to reset everything
    pub asking: bool,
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
            asking: false,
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
        self.asking = false;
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
            (form.asking, form.note) = (false, None);
            self.folders.saving = false;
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
            Edit::Reveal(field) if form.is_masked(field) => form.revealed.push(field),
            Edit::Reveal(field) => form.revealed.retain(|f| *f != field),
            Edit::Save => return self.save_settings(),
            Edit::Discard => (*form, look) = (SettingsForm::new(&self.config), true),
            Edit::AskReset => form.asking = true,
            Edit::KeepAll => {}
            Edit::AskClear(target) => self.storage.asking = Some((target, Instant::now())),
            Edit::Clear(target) => match asked {
                // "Confirm" comes up where "Clear" was, so a double click there must not be the answer
                Some((_, at)) if at.elapsed() < browse::DOUBLE_CLICK => self.storage.asking = asked,
                Some((of, _)) if of == target => return self.clear_target(target),
                _ => {}
            },
            // The file and the running app change only on the next save
            Edit::Reset => (*form, look) = (SettingsForm::new(&AppConfig::default()), true),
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
            let _ = config::save(path, &self.settings.whole, &self.config);
        }
    }

    /// Write `config` to the file and go on with it, or change nothing. `done` says that it worked.
    pub fn use_settings(&mut self, config: AppConfig, done: &str) -> Task<Message> {
        let saved = match &self.config_path {
            Some(path) => config::save(path, &config, &self.config).map_err(|e| format!("{e:#}")),
            None => Err("there is no home directory".into()),
        };
        let kept = match saved {
            Ok(kept) => kept,
            Err(why) => return self.tell(Err(format!("Settings not saved: {why}"))),
        };
        self.config_warning = None;
        self.settings = SettingsForm::new(&config);
        // An answer that is still to come is about other folders
        self.folders.asked += 1;
        let over = match kept {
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
        };
        Task::batch([self.reload(config), over])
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

pub fn view(app: &App) -> Element<'_, Action> {
    let form = &app.settings;
    // Always there, as the cards would lose their scroll position if they moved up
    let note = match &form.note {
        Some((_, Ok(note))) => container(text(note).size(14)).padding([8, 20]).style(theme::success_bar),
        Some((_, Err(why))) => container(text(why).size(14)).padding([8, 20]).style(theme::error_bar),
        None => container(space()),
    };
    let cards = responsive(|size| {
        let (cards, most) = if size.width < WIDE {
            (column![general(form), archives(form, app.extractor), services(form), sync(form, app.has_rsync)], 920)
        } else {
            // About as high as each other. Tab goes down the left one, then down the right one.
            let left = column![general(form), services(form)].spacing(GAP);
            let right = column![archives(form, app.extractor), sync(form, app.has_rsync)].spacing(GAP);
            (column![row![left, right].spacing(GAP)], 1400)
        };
        let cards = cards.push(storage::view(app)).spacing(GAP).max_width(most);
        let cards = container(cards).center_x(Fill).padding([4, 20]);
        scrollable(cards).id(focus::SETTINGS).width(Fill).height(Fill).into()
    });
    let version = text(super::NAME_AND_VERSION).size(12).style(theme::muted);
    // Below the list and not in it, to be in view however far that is scrolled
    let footer = container(version).center_x(Fill).padding([6, 20]);
    column![bar(form, app.folders.saving), note.width(Fill), cards, footer].into()
}

fn general(form: &SettingsForm) -> Element<'_, Action> {
    let draft = &form.draft;
    let themes = pick_list(ThemeName::ALL, Some(draft.theme), |theme| Action::Settings(Edit::Theme(theme)))
        .style(theme::picker)
        .padding([6, 10])
        .text_size(14)
        .width(200);
    let notifications = || {
        choice(
            "Notifications",
            "Say when downloads are done",
            NOTIFY.map(|(label, mode, pick)| (label, mode == draft.notifications.then_some(draft.notify_mode), pick)),
        )
    };
    card(
        "General & Browse",
        [
            line("Theme", "Shown at once, kept once saved. System follows the desktop", theme::muted, themes.into()),
            typed(form, Field::OutputDir, "Download directory", "Blank is ~/Downloads/Comics", ""),
            typed(form, Field::Concurrent, "Parallel downloads", "From 1 to 5; the others wait", ""),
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
        ]
        .into_iter()
        .chain(notify::SUPPORTED.then(notifications))
        .chain([
            switch(
                "Confirm before closing",
                "Ask before closing during active downloads or sync",
                draft.confirm_close_active,
                |c| c.confirm_close_active ^= true,
            ),
            typed(form, Field::CoverCache, "Cover cache", "Most space for covers on disk, in MiB; 0 keeps none", ""),
        ]),
    )
}

fn archives(form: &SettingsForm, extractor: Option<Extractor>) -> Element<'_, Action> {
    let draft = &form.draft;
    let converts = match extractor {
        Some(Extractor::Unrar) => "With unrar, which is installed",
        Some(Extractor::SevenZip) => "With 7z, which is installed",
        Some(Extractor::Bsdtar) => "With bsdtar, which is installed",
        None => "Needs unrar, 7z or bsdtar. None was found when baxter started",
    };
    card(
        "Archives & Post-processing",
        [
            switch(
                "Verify archives",
                "Decode every page. A bad comic fails, or is named if others of its pack are good",
                draft.verify_archives,
                |c| {
                    c.verify_archives ^= true;
                },
            ),
            switch("Unpack .zip packs", "A .zip of pages becomes a .cbz. Off keeps every .zip", draft.auto_unzip, |c| {
                c.auto_unzip ^= true
            }),
            switch("Convert .cbr to .cbz", converts, draft.convert_cbr, |c| c.convert_cbr ^= true),
            switch("Strip junk files", "Remove __MACOSX, Thumbs.db and the like from .cbz files", draft.strip_junk_files, |c| {
                c.strip_junk_files ^= true;
            }),
            switch("Clean file names", "Remove release tags such as (Digital)", draft.clean_filenames, |c| {
                c.clean_filenames ^= true
            }),
            switch(
                "Series folders from ComicVine",
                "Save to Title (Year); goes before the next one",
                draft.organize_series_folders,
                |c| c.organize_series_folders ^= true,
            ),
            switch("Group by series", "Save to a folder named after the series in the title", draft.group_by_series, |c| {
                c.group_by_series ^= true;
            }),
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
            ),
            switch("Local staging", "Work in the staging directory, then move the result", draft.use_local_staging, |c| {
                c.use_local_staging ^= true;
            }),
            typed(form, Field::StagingDir, "Staging directory", "Blank is in the cache directory", ""),
        ],
    )
}

fn services(form: &SettingsForm) -> Element<'_, Action> {
    let draft = &form.draft;
    card(
        "ComicVine & Komga",
        [
            switch("ComicVine", "Experimental: look comics up. Needs an API key", draft.comicvine_enabled, |c| {
                c.comicvine_enabled ^= true;
            }),
            typed(form, Field::VineKey, "ComicVine API key", "Blank uses COMICVINE_API_KEY from the environment", ""),
            switch("Embed ComicInfo.xml", "Tag .cbz files that have none. Needs ComicVine", draft.embed_comicinfo_xml, |c| {
                c.embed_comicinfo_xml ^= true;
            }),
            typed(form, Field::KomgaUrl, "Komga address", "Its books are marked as owned. Needs a key too", "http://nas:25600"),
            typed(form, Field::KomgaKey, "Komga API key", "From the account settings of Komga", ""),
        ],
    )
}

fn sync(form: &SettingsForm, has_rsync: bool) -> Element<'_, Action> {
    let draft = &form.draft;
    let destination = match has_rsync {
        true => "Where Sync sends downloads; blank is off",
        false => "Needs rsync, which was not found when baxter started",
    };
    card(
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
    )
}

fn bar(form: &SettingsForm, saving: bool) -> Element<'_, Action> {
    let act = |label, style: fn(&iced::Theme, button::Status) -> button::Style, edit: Option<Edit>| {
        button(text(label).size(14)).padding([7, 16]).style(style).on_press_maybe(edit.map(Action::Settings))
    };
    let bar = if form.asking {
        let question = "Set everything to its default, API keys too? Nothing is written until you save.";
        row![
            text(question).size(14).style(theme::warning).width(Fill),
            act("Keep", theme::secondary, Some(Edit::KeepAll)),
            act("Reset all", theme::primary, Some(Edit::Reset)),
        ]
    } else {
        let (state, ink): (String, theme::Ink) = match form.errors.len() {
            0 if saving => ("Checking the folders...".to_string(), theme::muted),
            0 if form.dirty => ("Unsaved changes. Queued downloads keep their settings.".to_string(), theme::muted),
            0 => (String::new(), theme::muted),
            1 => ("1 setting has to be corrected".to_string(), theme::danger),
            n => (format!("{n} settings have to be corrected"), theme::danger),
        };
        row![
            text("Settings").size(18),
            text(state).size(13).style(ink).width(Fill),
            act("Reset to defaults", theme::secondary, Some(Edit::AskReset)),
            act("Discard", theme::secondary, form.dirty.then_some(Edit::Discard)),
            act("Save", theme::primary, form.can_save().then_some(Edit::Save)),
        ]
    };
    container(bar.spacing(12).align_y(Center)).padding([12, 20]).into()
}

pub(super) fn card<'a>(title: &'a str, lines: impl IntoIterator<Item = Element<'a, Action>>) -> Element<'a, Action> {
    card_with(text(title).size(16).style(theme::accent).into(), lines)
}

/// A card with more than a title at its top
pub(super) fn card_with<'a>(
    header: Element<'a, Action>,
    lines: impl IntoIterator<Item = Element<'a, Action>>,
) -> Element<'a, Action> {
    container(column![header, column(lines).spacing(16)].spacing(16)).padding(18).width(Fill).style(theme::panel).into()
}

/// What a setting is, and what changes it
pub(super) fn line<'a>(label: &'a str, hint: &'a str, ink: theme::Ink, control: Element<'a, Action>) -> Element<'a, Action> {
    let hint = (!hint.is_empty()).then(|| text(hint).size(12).style(ink));
    let about = column![text(label).size(14)].push(hint).spacing(3).width(FillPortion(1));
    row![about, container(control).width(FillPortion(1))].spacing(20).align_y(Center).into()
}

fn switch<'a>(label: &'a str, hint: &'a str, on: bool, flip: Set) -> Element<'a, Action> {
    let control = toggler(on).on_toggle(move |_| Action::Settings(Edit::Set(flip)));
    line(label, hint, theme::muted, control.into())
}

/// A switch, and below it what matters only while it is on
fn with_parts<'a, const N: usize>(switch: Element<'a, Action>, on: bool, parts: [Element<'a, Action>; N]) -> Element<'a, Action> {
    column![switch].extend(parts.into_iter().filter(|_| on)).spacing(16).into()
}

/// Each option has a label, whether it is picked, and what picks it
fn choice<'a, const N: usize>(label: &'a str, hint: &'a str, options: [(&'a str, bool, Set); N]) -> Element<'a, Action> {
    let options = options.map(|(label, picked, pick)| {
        let style = theme::nav(picked);
        button(text(label).size(13)).padding([6, 10]).style(style).on_press(Action::Settings(Edit::Set(pick))).into()
    });
    line(label, hint, theme::muted, row(options).spacing(2).into())
}

fn typed<'a>(form: &'a SettingsForm, field: Field, label: &'a str, hint: &'a str, example: &str) -> Element<'a, Action> {
    let masked = form.is_masked(field);
    let input = text_input(example, &form.typed[field as usize])
        .on_input(move |value| Action::Settings(Edit::Type(field, value)))
        .secure(masked)
        .style(theme::input)
        .padding([6, 10])
        .size(14);
    let reveal = field.is_secret().then(|| {
        let label = text(if masked { "Show" } else { "Hide" }).size(13);
        button(label).padding([6, 12]).style(theme::secondary).on_press(Action::Settings(Edit::Reveal(field)))
    });
    let error = form.errors.iter().find(|(f, _)| *f == field).map(|(_, why)| text(why).size(12).style(theme::danger));
    let control = column![row![input].push(reveal).spacing(8).align_y(Center)].push(error).spacing(4);
    line(label, hint, theme::muted, control.into())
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
        assert!(widgets(archives(&off, None)) < widgets(archives(&on, None)));
        for field in Field::ALL {
            assert_eq!(field.is_hidden(&off.draft), matches!(field, Field::Dimension | Field::Quality), "{field:?}");
            assert!(!field.is_hidden(&on.draft), "{field:?}");
        }
    }
}
