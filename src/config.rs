//! The settings, and the file that keeps them between sessions.

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Unknown keys are ignored, so that the `config.toml` of rustcomic loads too
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Download destination; may start with `~`
    pub output_dir: String,
    /// Where to work before moving to `output_dir`; empty means `baxter/staging` in the cache directory
    pub staging_dir: String,
    pub clean_filenames: bool,
    pub auto_unzip: bool,
    pub convert_cbr: bool,
    pub group_by_series: bool,
    /// Save to `<output_dir>/<Title (Year)>/`, both taken from ComicVine
    pub organize_series_folders: bool,
    pub use_local_staging: bool,
    /// How many comics download at once
    pub max_concurrent_downloads: usize,
    /// Over how many connections one large file downloads at once, from 1 to 8, each fetching another
    /// part of it. 1 is a single stream from start to end, as is any file that is small, or whose
    /// server does not send parts. The speed limit is for all connections together.
    pub download_segments: usize,
    /// How fast all downloads together may be, in KiB per second; 0 is no limit
    pub speed_limit_kib: u64,
    /// Decode every page of a downloaded `.cbz`, check that a `.cbr` or `.cb7` is
    /// whole, and fail the download on a bad one, or on a pack of only such. Off, a comic archive is still
    /// renamed after its contents, but a damaged or unknown one is kept.
    pub verify_archives: bool,
    /// Remove `__MACOSX`, `Thumbs.db` and the like from downloaded `.cbz` files
    pub strip_junk_files: bool,
    /// Resize and re-encode the pages of downloaded `.cbz` files
    pub optimize_images: bool,
    pub optimize_format: PageFormat,
    /// The longest side a page may keep
    pub optimize_max_dimension: u32,
    pub optimize_quality: u8,
    /// Search filters
    pub date: Option<u32>,
    pub min: Option<u32>,
    pub max: Option<u32>,
    /// The view that results open in
    #[serde(deserialize_with = "view_mode")]
    pub view: ViewMode,
    /// The most covers beside each other; None, `"auto"` in the file, is as many as there is room for
    #[serde(serialize_with = "or_auto", deserialize_with = "grid_columns")]
    pub grid_max_columns: Option<usize>,
    /// How many rows of covers the window is to have room for; None as above
    #[serde(serialize_with = "or_auto", deserialize_with = "grid_rows")]
    pub grid_visible_rows: Option<usize>,
    /// How far a touchpad scrolls, for each pixel that the system says; not the wheel of a mouse
    #[serde(deserialize_with = "touchpad_speed")]
    pub touchpad_scroll_speed: f64,
    /// The colors of the GUI
    #[serde(deserialize_with = "theme_name")]
    pub theme: ThemeName,
    /// Size cap of the cover cache on disk, in MiB
    pub max_cover_cache_mb: u64,
    /// Experimental: look comics up on ComicVine
    pub comicvine_enabled: bool,
    /// Blank falls back to `COMICVINE_API_KEY`
    pub comicvine_api_key: String,
    /// Add `ComicInfo.xml` to downloaded `.cbz` files that have none
    pub embed_comicinfo_xml: bool,
    /// A Komga server, whose books are marked as owned
    pub komga_url: Option<String>,
    pub komga_api_key: Option<String>,
    /// Where `rsync` pushes downloads, as `host:path` or a directory; empty is off
    pub rsync_destination: String,
    /// Sync each download as it completes
    pub rsync_auto_sync: bool,
    /// Remove the local files once they are synced
    pub rsync_delete_local: bool,
    /// More arguments for `rsync`, quoted as for a shell
    pub rsync_extra_args: String,
    /// Say when downloads are done
    pub notifications: bool,
    pub notify_mode: NotifyMode,
    /// Ask before the GUI closes while something downloads or syncs
    pub confirm_close_active: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            output_dir: "~/Downloads/Comics".into(),
            staging_dir: String::new(),
            clean_filenames: true,
            auto_unzip: true,
            convert_cbr: false,
            group_by_series: false,
            organize_series_folders: true,
            use_local_staging: true,
            max_concurrent_downloads: 2,
            download_segments: 4,
            speed_limit_kib: 0,
            verify_archives: true,
            strip_junk_files: true,
            optimize_images: false,
            optimize_format: PageFormat::Jpeg,
            optimize_max_dimension: 2048,
            optimize_quality: 85,
            date: None,
            min: None,
            max: None,
            view: ViewMode::Scroll,
            grid_max_columns: GRID_COLUMNS,
            grid_visible_rows: GRID_ROWS,
            touchpad_scroll_speed: TOUCHPAD_SPEED,
            theme: ThemeName::Dark,
            max_cover_cache_mb: 100,
            comicvine_enabled: false,
            comicvine_api_key: String::new(),
            embed_comicinfo_xml: false,
            komga_url: None,
            komga_api_key: None,
            rsync_destination: String::new(),
            rsync_auto_sync: false,
            rsync_delete_local: false,
            rsync_extra_args: String::new(),
            notifications: true,
            notify_mode: NotifyMode::QueueComplete,
            confirm_close_active: true,
        }
    }
}

/// How the results are shown
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    /// Without covers
    List,
    Grid,
    /// The grid, with each next page added below as its end nears
    #[default]
    Scroll,
}

/// Anything but a known view is the default: a typo here must not cost the other settings
fn view_mode<'de, D: serde::Deserializer<'de>>(input: D) -> Result<ViewMode, D::Error> {
    Ok(toml::Value::deserialize(input)?.try_into().unwrap_or_default())
}

const GRID_COLUMNS: Option<usize> = Some(6);
const GRID_ROWS: Option<usize> = Some(3);
pub const MIN_COLUMNS: usize = 2;
pub const MAX_COLUMNS: usize = 12;
pub const MIN_ROWS: usize = 1;
pub const MAX_ROWS: usize = 6;

/// A setting that is None has to be in the file too, or it would be the default the next time
fn or_auto<S: serde::Serializer>(limit: &Option<usize>, out: S) -> Result<S::Ok, S::Error> {
    match limit {
        Some(limit) => limit.serialize(out),
        None => out.serialize_str("auto"),
    }
}

/// A number within bounds, or "auto". As for the view, anything else is the default.
fn limit<'de, D>(input: D, least: usize, most: usize, default: Option<usize>) -> Result<Option<usize>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match toml::Value::deserialize(input)? {
        toml::Value::Integer(n) => Some(usize::try_from(n).unwrap_or(0).clamp(least, most)),
        toml::Value::String(word) if word.trim().eq_ignore_ascii_case("auto") => None,
        _ => default,
    })
}

fn grid_columns<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<usize>, D::Error> {
    limit(input, MIN_COLUMNS, MAX_COLUMNS, GRID_COLUMNS)
}

fn grid_rows<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<usize>, D::Error> {
    limit(input, MIN_ROWS, MAX_ROWS, GRID_ROWS)
}

/// macOS speeds touchpads up itself. On Wayland, browsers are about this much faster than what it says.
const TOUCHPAD_SPEED: f64 = if cfg!(target_os = "macos") { 1.0 } else { 1.6 };
pub const MIN_TOUCHPAD_SPEED: f64 = 0.5;
pub const MAX_TOUCHPAD_SPEED: f64 = 4.0;

/// A number within bounds. As for the view, anything else is the default.
fn touchpad_speed<'de, D: serde::Deserializer<'de>>(input: D) -> Result<f64, D::Error> {
    let speed = match toml::Value::deserialize(input)? {
        toml::Value::Integer(n) => n as f64,
        toml::Value::Float(n) if !n.is_nan() => n,
        _ => TOUCHPAD_SPEED,
    };
    Ok(speed.clamp(MIN_TOUCHPAD_SPEED, MAX_TOUCHPAD_SPEED))
}

/// The colors of the GUI. All after `Light` are those of rustcomic; its `terminal` has no
/// colors of its own, and is `Dark` here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeName {
    /// Dark or light, as the desktop is
    System,
    #[default]
    Dark,
    Light,
    Catppuccin,
    Gruvbox,
    TokyoNight,
    Nord,
    RosePine,
    Dracula,
    SilverAge,
    Halftone,
    Newsprint,
}

impl ThemeName {
    pub const ALL: [Self; 12] = [
        Self::System,
        Self::Dark,
        Self::Light,
        Self::Catppuccin,
        Self::Gruvbox,
        Self::TokyoNight,
        Self::Nord,
        Self::RosePine,
        Self::Dracula,
        Self::SilverAge,
        Self::Halftone,
        Self::Newsprint,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System (Auto)",
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Catppuccin => "Catppuccin",
            Self::Gruvbox => "Gruvbox",
            Self::TokyoNight => "Tokyo Night",
            Self::Nord => "Nord",
            Self::RosePine => "Rosé Pine",
            Self::Dracula => "Dracula",
            Self::SilverAge => "Silver Age",
            Self::Halftone => "Halftone",
            Self::Newsprint => "Newsprint",
        }
    }
}

impl fmt::Display for ThemeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Anything but a known name, in any case, is the default, as for the view
fn theme_name<'de, D: serde::Deserializer<'de>>(input: D) -> Result<ThemeName, D::Error> {
    let value = toml::Value::deserialize(input)?;
    let name = value.as_str().unwrap_or_default().trim().to_ascii_lowercase();
    Ok(toml::Value::String(name).try_into().unwrap_or_default())
}

/// What optimized pages are encoded as
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageFormat {
    Jpeg,
    Webp,
}

/// When a notification is sent
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyMode {
    /// Once, when nothing is left to download or sync
    QueueComplete,
    PerDownload,
}

pub const MIN_CONCURRENT: usize = 1;
pub const MAX_CONCURRENT: usize = 5;
pub const MIN_SEGMENTS: usize = 1;
pub const MAX_SEGMENTS: usize = 8;
pub const MIN_DIMENSION: u32 = 512;
pub const MAX_DIMENSION: u32 = 8192;
pub const MIN_QUALITY: u8 = 50;
pub const MAX_QUALITY: u8 = 98;

impl AppConfig {
    /// The download limit, within bounds whatever the file says
    pub fn concurrent_downloads(&self) -> usize {
        self.max_concurrent_downloads.clamp(MIN_CONCURRENT, MAX_CONCURRENT)
    }

    /// The connections for one file, within bounds whatever the file says
    pub fn segments(&self) -> usize {
        self.download_segments.clamp(MIN_SEGMENTS, MAX_SEGMENTS)
    }

    /// The page size limit, within bounds whatever the file says
    /// In bytes per second; 0 is no limit
    pub fn speed_limit(&self) -> u64 {
        self.speed_limit_kib.saturating_mul(1024)
    }

    pub fn max_dimension(&self) -> u32 {
        self.optimize_max_dimension.clamp(MIN_DIMENSION, MAX_DIMENSION)
    }

    /// The encoding quality, within bounds whatever the file says
    pub fn quality(&self) -> u8 {
        self.optimize_quality.clamp(MIN_QUALITY, MAX_QUALITY)
    }

    /// The API key from the settings, or else the environment; empty without one
    pub fn comicvine_key(&self) -> String {
        match self.comicvine_api_key.trim() {
            "" => std::env::var("COMICVINE_API_KEY").unwrap_or_default().trim().to_string(),
            key => key.to_string(),
        }
    }

    /// The URL, without trailing slashes, and the key, if both are set
    pub fn komga(&self) -> Option<(String, String)> {
        let url = self.komga_url.as_deref()?.trim().trim_end_matches('/');
        let key = self.komga_api_key.as_deref()?.trim();
        (!url.is_empty() && !key.is_empty()).then(|| (url.into(), key.into()))
    }

    /// The size cap of the cover cache in bytes
    pub fn cover_cache_bytes(&self) -> u64 {
        self.max_cover_cache_mb.saturating_mul(1024 * 1024)
    }

    pub fn output_path(&self) -> PathBuf {
        if self.output_dir.trim().is_empty() { absolute(&Self::default().output_dir) } else { absolute(&self.output_dir) }
    }

    /// The directory that staging work goes into
    pub fn staging_root(&self) -> PathBuf {
        if self.staging_dir.trim().is_empty() {
            default_staging(std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from), dirs::home_dir())
        } else {
            absolute(&self.staging_dir)
        }
    }
}

/// `path` with `~` expanded, from the current directory if it is relative
pub fn absolute(path: &str) -> PathBuf {
    let expanded = shellexpand(path);
    std::path::absolute(&expanded).unwrap_or(expanded)
}

/// Simple shell expansion for ~ in paths
pub fn shellexpand(path: &str) -> PathBuf {
    let separator = std::path::is_separator;
    let rest = path.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with(separator));
    match (rest, dirs::home_dir()) {
        // Trim so that "~//x" stays inside home: joining "/x" would replace it.
        (Some(rest), Some(home)) => home.join(rest.trim_start_matches(separator)),
        _ => PathBuf::from(path),
    }
}

/// `path` with the home directory written as `~`
pub fn short(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// `$XDG_CACHE_HOME/baxter/<name>`, or the same under `~/.cache`
pub fn cache_dir(name: &str) -> Option<PathBuf> {
    let xdg = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from);
    Some(base_dir(xdg, dirs::home_dir(), ".cache")?.join("baxter").join(name))
}

/// `$XDG_CACHE_HOME/baxter/staging`, or the same under `~/.cache`. On disk,
/// as the temp directory is often held in memory.
fn default_staging(xdg: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    match base_dir(xdg, home, ".cache") {
        Some(base) => base.join("baxter/staging"),
        None => std::env::temp_dir().join("baxter-staging"),
    }
}

/// `$XDG_CONFIG_HOME/baxter/config.toml`, or the same under `~/.config`
pub fn path() -> Option<PathBuf> {
    path_in(std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from), dirs::home_dir())
}

fn path_in(xdg: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    Some(base_dir(xdg, home, ".config")?.join("baxter/config.toml"))
}

/// An XDG base directory: the variable's value, or `fallback` under `home`
fn base_dir(xdg: Option<PathBuf>, home: Option<PathBuf>, fallback: &str) -> Option<PathBuf> {
    // The XDG specification says to ignore a relative path
    xdg.filter(|p| p.is_absolute()).or_else(|| Some(home?.join(fallback)))
}

/// The saved settings, or None if there is no file yet
pub fn load(path: &Path) -> Result<Option<AppConfig>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("Cannot read the file"),
    };
    // Only where it is wrong: the rest of the error may quote an API key
    let config = toml::from_str(&text).map_err(|e: toml::de::Error| match e.span() {
        Some(span) => {
            let before = text.bytes().take(span.start);
            anyhow!("there is a mistake on line {}", before.filter(|b| *b == b'\n').count() + 1)
        }
        None => anyhow!("it is not valid TOML"),
    })?;
    Ok(Some(config))
}

/// A copy of the file that [`save`] replaced
#[derive(Debug)]
pub struct Kept {
    pub path: PathBuf,
    /// [`load`] could not use it. Else it was changed by someone else.
    pub broken: bool,
}

/// Replace the file as a whole, so that it is never left half written. Keys that are not
/// ours, such as those of rustcomic, stay; comments do not. A file that [`load`] cannot use,
/// or that has other settings than the `known` ones, last loaded or saved, is kept under
/// another name.
pub fn save(path: &Path, config: &AppConfig, known: &AppConfig) -> Result<Option<Kept>> {
    let mut text = toml::to_string_pretty(config)?;
    let old = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).context("Cannot read the old file"),
    };
    let mut kept = None;
    let readable = std::str::from_utf8(&old).ok().and_then(|old| Some((old, toml::from_str::<AppConfig>(old).ok()?)));
    match readable {
        Some((text_of_old, found)) => {
            if !old.is_empty() && found != *known {
                let path = back_up(path, "backup", &old).context("Cannot keep the changed file")?;
                kept = Some(Kept { path, broken: false });
            }
            let mut others: toml::Table = toml::from_str(text_of_old)?;
            // As JSON, since TOML leaves out the options that are not set
            let ours = serde_json::to_value(config)?;
            others.retain(|key, _| ours.get(key).is_none());
            // All of ours are plain values, so that no table is open here
            text += &toml::to_string_pretty(&others)?;
        }
        None => {
            let path = back_up(path, "corrupt", &old).context("Cannot keep the broken file")?;
            kept = Some(Kept { path, broken: true });
        }
    }
    write_atomic(path, text.as_bytes())?;
    Ok(kept)
}

/// Write `bytes` to a new file beside `path`, never over an earlier one
fn back_up(path: &Path, kind: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let mut name = format!("{kind}-{now}");
    let mut number = 1;
    let (backup, mut file) = loop {
        let backup = path.with_extension(format!("{name}.toml"));
        match private().create_new(true).open(&backup) {
            Ok(file) => break (backup, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                number += 1;
                name = format!("{kind}-{now}-{number}");
            }
            Err(e) => return Err(e),
        }
    };
    let written = file.write_all(bytes).and_then(|()| sync(&file));
    drop(file);
    written.inspect_err(|_| {
        let _ = fs::remove_file(&backup);
    })?;
    Ok(backup)
}

/// To write a file that only its owner may read, as it may hold an API key
fn private() -> OpenOptions {
    let mut options = File::options();
    options.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// Write to a file beside `path`, then rename it over `path`
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // A symlinked file, as dotfile managers make, stays a link
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut temp = target.clone().into_os_string();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    // A leftover of a killed run would keep its own permissions
    let _ = fs::remove_file(&temp);
    let write = || {
        let mut file = private().create(true).truncate(true).open(&temp)?;
        file.write_all(bytes)?;
        // On disk before the rename, so that a crash leaves the old or the new
        file.sync_all()
    };
    // The file is closed by now
    write().and_then(|()| replace(&temp, &target)).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// Rename the finished file `from` to `to`, over what is there. Both must be closed:
/// SMB, FUSE and the like may refuse to replace or move a file that is open.
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(test)]
    tests::assert_closed(&[from, to]);
    fs::rename(from, to)
}

/// [`replace`] what is at `to`, which is first moved to `spare`, if given
pub fn replace_sparing(from: &Path, to: &Path, spare: Option<&Path>) -> io::Result<()> {
    let Some(spare) = spare else { return replace(from, to) };
    replace(to, spare)?;
    replace(from, to).inspect_err(|_| {
        let _ = replace(spare, to);
    })
}

/// Wait until `file` is on disk. A network mount may only now say that it is full.
pub fn sync(file: &File) -> io::Result<()> {
    match file.sync_all() {
        // The file system cannot tell, which is no failed write
        Err(e) if matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput) => Ok(()),
        other => other,
    }
}

/// [`sync`] for a file that is closed already
pub fn sync_path(path: &Path) -> io::Result<()> {
    // Windows flushes only a file that is open for writing. Elsewhere, one that is read-only must work too.
    sync(&File::options().read(true).write(cfg!(windows)).open(path)?)
}

/// Bumped when an older version could not read `history.json` any more
const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Contents<T> {
    schema_version: u32,
    items: T,
}

/// The items of a JSON file, none without one. A broken file is moved aside,
/// with a warning; an error means the file must not be written over.
pub fn read_items<T: DeserializeOwned>(path: &Path) -> Result<(Vec<T>, Option<String>), String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), None)),
        Err(e) => return Err(e.to_string()),
    };
    match serde_json::from_slice::<Contents<Vec<T>>>(&bytes) {
        Ok(contents) if contents.schema_version <= SCHEMA_VERSION => Ok((contents.items, None)),
        Ok(_) => Err("written by a newer version".into()),
        Err(e) => {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            let backup = path.with_extension(format!("corrupt-{now}.json"));
            fs::rename(path, &backup).map_err(|e| format!("broken, and cannot be moved aside: {e}"))?;
            Ok((Vec::new(), Some(format!("{} was broken ({e}); kept as {}", short(path), short(&backup)))))
        }
    }
}

pub fn write_items<T: Serialize>(path: &Path, items: &[T]) -> io::Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(&Contents { schema_version: SCHEMA_VERSION, items })?)
}

/// The file whose lock guards `path`, not locked yet
pub fn lock_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    File::options().create(true).truncate(false).write(true).open(path.with_extension("lock"))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::download::tests::temp_dir;

    /// Every setting differs from its default, but for the highest issue
    pub fn changed() -> AppConfig {
        AppConfig {
            output_dir: "~/Comics é".into(),
            staging_dir: "/tmp/stage".into(),
            clean_filenames: false,
            auto_unzip: false,
            convert_cbr: true,
            group_by_series: true,
            organize_series_folders: false,
            use_local_staging: false,
            max_concurrent_downloads: 4,
            download_segments: 6,
            speed_limit_kib: 512,
            verify_archives: false,
            strip_junk_files: false,
            optimize_images: true,
            optimize_format: PageFormat::Webp,
            optimize_max_dimension: 1600,
            optimize_quality: 70,
            date: Some(2020),
            min: Some(2),
            max: None,
            view: ViewMode::List,
            grid_max_columns: Some(8),
            grid_visible_rows: None,
            touchpad_scroll_speed: 2.3,
            theme: ThemeName::Nord,
            max_cover_cache_mb: 5,
            comicvine_enabled: true,
            komga_url: Some("http://nas:25600".into()),
            komga_api_key: Some("key".into()),
            comicvine_api_key: "k".into(),
            embed_comicinfo_xml: true,
            rsync_destination: "host:/c".into(),
            rsync_auto_sync: true,
            rsync_delete_local: true,
            rsync_extra_args: r#"-e "ssh -p 2222""#.into(),
            notifications: false,
            notify_mode: NotifyMode::PerDownload,
            confirm_close_active: false,
        }
    }

    #[test]
    fn round_trip() {
        let dir = temp_dir();
        let path = dir.join("new/config.toml");
        assert_eq!(load(&path).unwrap(), None);
        let mut known = AppConfig::default();
        for config in [changed(), AppConfig::default()] {
            assert!(save(&path, &config, &known).unwrap().is_none());
            known = config.clone();
            assert_eq!(load(&path).unwrap(), Some(config));
        }
        // Missing keys keep their defaults
        fs::write(&path, "auto_unzip = false\n").unwrap();
        let old = load(&path).unwrap().unwrap();
        assert!(old.notifications && old.confirm_close_active);
        assert_eq!(old.notify_mode, NotifyMode::QueueComplete);
        assert_eq!(load(&path).unwrap(), Some(AppConfig { auto_unzip: false, ..AppConfig::default() }));
        assert!(load(&path).unwrap().unwrap().organize_series_folders);
        for broken in ["auto_unzip = \"yes\"", "not toml ["] {
            fs::write(&path, broken).unwrap();
            assert!(load(&path).is_err(), "{broken}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_keeps_foreign_keys_and_is_private() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        #[cfg(unix)]
        let mode = |path: &Path| std::os::unix::fs::PermissionsExt::mode(&fs::metadata(path).unwrap().permissions()) & 0o777;
        // Windows has no such modes: the file inherits who may read it from the user's folder
        #[cfg(windows)]
        let mode = |_: &Path| 0o600;
        fs::write(&path, "notify_terminal = true\nkomga_url = \"http://old\"\nmax = 9\n[extra]\na = 1\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        // Set in the file, but no longer in the settings
        let config = AppConfig { komga_url: None, max: None, ..changed() };
        let known = load(&path).unwrap().unwrap();
        assert!(save(&path, &config, &known).unwrap().is_none());
        assert_eq!((load(&path).unwrap(), mode(&path)), (Some(config), 0o600));
        let table: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((table["notify_terminal"].as_bool(), table["extra"]["a"].as_integer()), (Some(true), Some(1)));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary file is left");

        // What cannot be read may still hold a key that the user wants back
        let broken = "komga_api_key = \"k\"\nauto_unzip = 3\n";
        fs::write(&path, broken).unwrap();
        let kept = save(&path, &AppConfig::default(), &AppConfig::default()).unwrap().unwrap();
        assert!(kept.broken && kept.path.to_str().unwrap().contains("config.corrupt-"));
        assert_eq!((fs::read_to_string(&kept.path).unwrap().as_str(), mode(&kept.path)), (broken, 0o600));
        assert_eq!(load(&path).unwrap(), Some(AppConfig::default()));

        // Mended or changed by hand while the app ran
        let mended = "komga_api_key = \"k\"\nauto_unzip = false\n";
        fs::write(&path, mended).unwrap();
        let kept = save(&path, &changed(), &AppConfig::default()).unwrap().unwrap();
        assert!(!kept.broken && kept.path.to_str().unwrap().contains("config.backup-"));
        assert_eq!((fs::read_to_string(&kept.path).unwrap().as_str(), mode(&kept.path)), (mended, 0o600));
        assert_eq!(load(&path).unwrap(), Some(changed()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn backups_never_replace_each_other() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        // Several within a second
        let kept: Vec<_> = (0..5).map(|n| (n, back_up(&path, "corrupt", &[n]).unwrap())).collect();
        for (n, backup) in &kept {
            assert_eq!(fs::read(backup).unwrap(), [*n]);
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 5);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn without_a_backup_nothing_is_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir();
        let path = dir.join("config.toml");
        for old in ["auto_unzip = 3\n", "auto_unzip = false\n"] {
            fs::write(&path, old).unwrap();
            fs::set_permissions(&dir, PermissionsExt::from_mode(0o500)).unwrap();
            // Root may write anywhere
            let writable = File::create(dir.join("probe")).is_ok();
            let saved = save(&path, &changed(), &AppConfig::default());
            fs::set_permissions(&dir, PermissionsExt::from_mode(0o700)).unwrap();
            if !writable {
                assert!(format!("{:#}", saved.unwrap_err()).starts_with("Cannot keep the"));
                assert_eq!(fs::read_to_string(&path).unwrap(), old);
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_error_says_where_but_quotes_nothing() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        for (text, line) in [
            ("\nkomga_api_key = SEKRET", "line 2"),
            ("\nkomga_api_key = \"SEKRET", "line 2"),
            ("a = 1\n\nauto_unzip = \"SEKRET\"\n", "line 3"),
            ("optimize_format = \"SEKRET\"", "line 1"),
            ("komga_api_key = [\"SEKRET\"]", "line 1"),
            ("komga_api_key = \"SEKRET\"\nkomga_api_key = \"SEKRET\"", "line 2"),
        ] {
            fs::write(&path, text).unwrap();
            let why = format!("{:?}", load(&path).unwrap_err());
            assert!(why.contains(line) && !why.contains("SEKRET"), "{text}: {why}");
        }
        fs::write(&path, b"komga_api_key = \"SEKRET\xff\"").unwrap();
        assert!(!format!("{:?}", load(&path).unwrap_err()).contains("SEKRET"));
        fs::remove_dir_all(dir).unwrap();
    }

    /// Fails if this process has one of `paths` open. Checks nothing without /proc, as on macOS.
    pub fn assert_closed(paths: &[&Path]) {
        let Ok(open) = fs::read_dir("/proc/self/fd") else { return };
        let open: Vec<PathBuf> = open.flatten().filter_map(|fd| fs::read_link(fd.path()).ok()).collect();
        for path in paths.iter().filter_map(|p| fs::canonicalize(p).ok()) {
            assert!(!open.contains(&path), "{} is still open", path.display());
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn finds_open_files() {
        let dir = temp_dir();
        let (from, to) = (dir.join("a"), dir.join("b"));
        fs::write(&from, "new").unwrap();
        fs::write(&to, "old").unwrap();
        for path in [&from, &to] {
            let held = File::open(path).unwrap();
            assert!(std::panic::catch_unwind(|| assert_closed(&[&from, &to])).is_err());
            drop(held);
        }
        replace(&from, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"new");
        assert!(!from.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_write_leaves_no_temporary_file() {
        let dir = temp_dir();
        // Nothing can be renamed over a directory
        fs::create_dir(dir.join("taken")).unwrap();
        assert!(write_atomic(&dir.join("taken"), b"secret").is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn optimization_is_off_and_clamped() {
        let config: AppConfig = toml::from_str("").unwrap();
        assert!(config.verify_archives && config.strip_junk_files && !config.optimize_images);
        assert_eq!((config.optimize_format, config.max_dimension(), config.quality()), (PageFormat::Jpeg, 2048, 85));
        let out = |optimize_max_dimension, optimize_quality| {
            let config = AppConfig { optimize_max_dimension, optimize_quality, ..AppConfig::default() };
            (config.max_dimension(), config.quality())
        };
        assert_eq!((out(0, 0), out(u32::MAX, u8::MAX)), ((512, 50), (8192, 98)));
    }

    #[test]
    fn concurrent_downloads_default_and_clamp() {
        assert_eq!(AppConfig::default().max_concurrent_downloads, 2);
        // A file from before the setting
        assert_eq!(toml::from_str::<AppConfig>("").unwrap().concurrent_downloads(), 2);
        let clamped =
            |max_concurrent_downloads| AppConfig { max_concurrent_downloads, ..AppConfig::default() }.concurrent_downloads();
        assert_eq!([0, 1, 3, 5, 99].map(clamped), [1, 1, 3, 5, 5]);
    }

    /// Keys that only the terminal UI has are ignored whatever they hold, and the rest is kept
    #[test]
    fn a_rustcomic_config_still_loads() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        let shared =
            toml::to_string_pretty(&changed()).unwrap().replace("view = \"list\"\n", "").replace("theme = \"nord\"\n", "");
        for (view, theme, ui) in [
            (
                ViewMode::Grid,
                ThemeName::Nord,
                "view = \"grid\"\ngrid_results = 30\nlist_results = 48\nmax_grid_columns = 3\ntheme = \"nord\"\nnotify_terminal = true\n",
            ),
            (ViewMode::Scroll, ThemeName::Dark, "view = 3\ngrid_results = \"x\"\ntheme = [\"nord\"]\n"),
        ] {
            fs::write(&path, format!("{ui}{shared}")).unwrap();
            assert_eq!(load(&path).unwrap(), Some(AppConfig { view, theme, ..changed() }));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn limits_of_the_grid_round_trip_and_never_cost_the_file() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        let limits = |config: &AppConfig| (config.grid_max_columns, config.grid_visible_rows);
        // A file from before the settings
        assert_eq!(limits(&toml::from_str("auto_unzip = false").unwrap()), (Some(6), Some(3)));
        let columns = std::iter::once(None).chain((MIN_COLUMNS..=MAX_COLUMNS).map(Some));
        for grid_max_columns in columns {
            for grid_visible_rows in std::iter::once(None).chain((MIN_ROWS..=MAX_ROWS).map(Some)) {
                let config = AppConfig { grid_max_columns, grid_visible_rows, ..AppConfig::default() };
                save(&path, &config, &config).unwrap();
                assert_eq!(load(&path).unwrap(), Some(config));
                fs::remove_file(&path).unwrap();
            }
        }
        for (written, expected) in [
            ("\" Auto \"", (None, None)),
            ("0", (Some(2), Some(1))),
            ("-3", (Some(2), Some(1))),
            ("99", (Some(12), Some(6))),
            ("\"many\"", (Some(6), Some(3))),
            ("4.5", (Some(6), Some(3))),
            ("[4]", (Some(6), Some(3))),
        ] {
            fs::write(&path, format!("grid_max_columns = {written}\ngrid_visible_rows = {written}\nauto_unzip = false\n"))
                .unwrap();
            let config = load(&path).unwrap().unwrap();
            assert_eq!((limits(&config), config.auto_unzip), (expected, false), "{written}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_touchpad_speed_is_clamped_and_never_costs_the_file() {
        // A file from before the setting
        assert_eq!(toml::from_str::<AppConfig>("").unwrap().touchpad_scroll_speed, TOUCHPAD_SPEED);
        for (written, expected) in [
            ("1.25", 1.25),
            ("2", 2.0),
            ("0", 0.5),
            ("-1.5", 0.5),
            ("99", 4.0),
            ("inf", 4.0),
            ("nan", TOUCHPAD_SPEED),
            ("\"fast\"", TOUCHPAD_SPEED),
        ] {
            let config: AppConfig = toml::from_str(&format!("touchpad_scroll_speed = {written}\nauto_unzip = false\n")).unwrap();
            assert_eq!((config.touchpad_scroll_speed, config.auto_unzip), (expected, false), "{written}");
        }
    }

    #[test]
    fn themes_round_trip_and_unknown_ones_are_dark() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        // As users and rustcomic write them
        let names = [
            "system",
            "dark",
            "light",
            "catppuccin",
            "gruvbox",
            "tokyo-night",
            "nord",
            "rose-pine",
            "dracula",
            "silver-age",
            "halftone",
            "newsprint",
        ];
        for (theme, name) in ThemeName::ALL.into_iter().zip(names) {
            let config = AppConfig { theme, ..AppConfig::default() };
            save(&path, &config, &config).unwrap();
            assert!(fs::read_to_string(&path).unwrap().contains(&format!("theme = \"{name}\"\n")), "{name}");
            assert_eq!(load(&path).unwrap().unwrap().theme, theme);
        }
        for (written, theme) in [
            ("\"terminal\"", ThemeName::Dark),
            ("\"gruvbocks\"", ThemeName::Dark),
            ("\"\"", ThemeName::Dark),
            ("3", ThemeName::Dark),
            ("[\"nord\"]", ThemeName::Dark),
            ("\" Nord \"", ThemeName::Nord),
        ] {
            fs::write(&path, format!("theme = {written}\nauto_unzip = false\n")).unwrap();
            assert_eq!(load(&path).unwrap(), Some(AppConfig { theme, auto_unzip: false, ..AppConfig::default() }), "{written}");
        }
        assert_eq!(toml::from_str::<AppConfig>("").unwrap().theme, ThemeName::Dark);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_location_follows_xdg() {
        let path = |xdg: &str| path_in(Some(xdg.into()), Some("/h".into())).unwrap();
        // On Windows, a path without a drive is not absolute
        let x = if cfg!(windows) { "C:/x" } else { "/x" };
        assert_eq!(path(x), Path::new(x).join("baxter/config.toml"));
        for ignored in ["", "relative"] {
            assert_eq!(path(ignored), PathBuf::from("/h/.config/baxter/config.toml"));
        }
        assert_eq!(path_in(None, None), None);
    }

    #[test]
    fn default_staging_is_in_the_cache() {
        let root = |xdg: &str| default_staging(Some(xdg.into()), Some("/h".into()));
        let c = if cfg!(windows) { "C:/c" } else { "/c" };
        assert_eq!(root(c), Path::new(c).join("baxter/staging"));
        for ignored in ["", "relative"] {
            assert_eq!(root(ignored), PathBuf::from("/h/.cache/baxter/staging"));
        }
        assert_eq!(default_staging(None, None), std::env::temp_dir().join("baxter-staging"));
        assert!(AppConfig::default().staging_root().ends_with("baxter/staging"));
    }

    #[test]
    fn expands_home() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(shellexpand("~"), home);
        assert_eq!(shellexpand("~/Comics"), home.join("Comics"));
        assert_eq!(shellexpand("~//Comics"), home.join("Comics"));
        assert_eq!(shellexpand("/tmp/~"), PathBuf::from("/tmp/~"));
        assert_eq!(shellexpand("~other/x"), PathBuf::from("~other/x"));
    }
}
