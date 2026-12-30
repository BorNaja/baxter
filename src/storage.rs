//! What baxter keeps on disk besides comics and its two current files: how much that is, and
//! clearing it. All of it may block.

use crate::config::AppConfig;
use crate::diskcache::DiskCache;
use crate::history::Entry;
use crate::{archive, download};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// How many files, or directories of leftovers
    pub count: usize,
    pub bytes: u64,
}

impl Usage {
    fn add(&mut self, bytes: u64) {
        self.count += 1;
        self.bytes += bytes;
    }
}

/// Something that can be cleared
#[derive(Debug, Clone)]
pub enum Store {
    Cache(DiskCache),
    /// The copies that were kept of a broken or replaced one of these files
    Backups(Vec<PathBuf>),
    /// Staging directories that no download uses. The entries must be the whole history.
    Leftovers(Box<AppConfig>, Vec<Entry>),
}

impl Store {
    pub fn usage(&self) -> Usage {
        let mut usage = Usage::default();
        match self {
            Self::Cache(cache) => cache.files().for_each(|(_, size, _)| usage.add(size)),
            Self::Backups(files) => backups(files).for_each(|path| usage.add(path.metadata().map_or(0, |m| m.len()))),
            Self::Leftovers(config, entries) => {
                leftovers(config, entries).iter().for_each(|(dir, _)| usage.add(archive::size_of(dir)));
            }
        }
        usage
    }

    /// Delete all of it. Returns what is gone, or the first thing that could not be deleted.
    pub fn clear(&self) -> Result<Usage, String> {
        let mut gone = Usage::default();
        let mut failed = None;
        let mut note = |path: &Path, size: u64, deleted: io::Result<()>| match deleted {
            Ok(()) => gone.add(size),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => failed = failed.take().or(Some(format!("cannot delete {}: {e}", path.display()))),
        };
        match self {
            Self::Cache(cache) => cache.files().for_each(|(_, size, path)| note(&path, size, fs::remove_file(&path))),
            Self::Backups(files) => backups(files).for_each(|path| {
                let size = path.metadata().map_or(0, |m| m.len());
                note(&path, size, fs::remove_file(&path));
            }),
            Self::Leftovers(config, entries) => {
                // Each stays locked until it is gone
                for (dir, _held) in leftovers(config, entries) {
                    let size = archive::size_of(&dir);
                    note(&dir, size, fs::remove_dir_all(&dir));
                }
            }
        }
        failed.map_or(Ok(gone), Err)
    }
}

/// How long to wait for locks in all. Windows has no fork to wait for.
const LOCK_WAIT: Duration = Duration::from_millis(if cfg!(unix) { 50 } else { 0 });

/// As [`download::leftovers`], each locked, for while downloads run: also without those of this
/// process and those that a download works in, which may be unlocked for a moment while a comic
/// is kept
fn leftovers(config: &AppConfig, entries: &[Entry]) -> Vec<(PathBuf, fs::File)> {
    let mut dirs = download::leftovers(config, entries);
    dirs.retain(|dir| {
        !download::is_of_this_process(dir) && entries.iter().all(|e| e.part.as_deref().and_then(Path::parent) != Some(dir))
    });
    let until = Instant::now() + LOCK_WAIT;
    // A program that this process starts has a copy of every lock from its fork to its exec. So
    // one that was just let go, as after `usage`, may still be held for a moment.
    let hold = |dir: PathBuf| loop {
        match download::hold(&dir) {
            Ok(lock) => return Some((dir, lock)),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => sleep(Duration::from_millis(5)),
            Err(_) => return None,
        }
    };
    dirs.into_iter().filter_map(hold).collect()
}

/// The files that [`crate::config`] made beside these, such as `config.backup-1766900000.toml`
/// or `history.corrupt-1766900000-2.json`
fn backups(files: &[PathBuf]) -> impl Iterator<Item = PathBuf> {
    files.iter().flat_map(|file| {
        let part = |part: Option<&std::ffi::OsStr>| part.unwrap_or_default().to_string_lossy().into_owned();
        let (stem, extension) = (part(file.file_stem()), format!(".{}", part(file.extension())));
        let is_backup = move |name: &str| {
            let kind = name.strip_prefix(&stem).and_then(|n| n.strip_suffix(&extension));
            let number = kind.and_then(|k| k.strip_prefix(".backup-").or_else(|| k.strip_prefix(".corrupt-")));
            number.is_some_and(|n| n.split('-').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
        };
        let beside = file.parent().and_then(|dir| fs::read_dir(dir).ok()).into_iter().flatten().flatten();
        beside
            .filter(move |e| e.file_type().is_ok_and(|t| t.is_file()) && e.file_name().to_str().is_some_and(&is_backup))
            .map(|e| e.path())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::files_in;
    use crate::download::tests::temp_dir;

    fn names(dir: &Path) -> Vec<String> {
        files_in(dir).into_iter().map(|(name, _)| name).collect()
    }

    #[test]
    fn a_cache_loses_only_its_own_files() {
        let dir = temp_dir();
        let cache = DiskCache { dir: dir.clone(), extension: "img" };
        cache.write("a", b"12345");
        fs::write(dir.join("1-1.tmp"), "123").unwrap();
        fs::write(dir.join("Saga.cbz"), "comic").unwrap();
        fs::create_dir(dir.join("folder.img")).unwrap();
        let store = Store::Cache(cache);
        assert_eq!(store.usage(), Usage { count: 2, bytes: 8 });
        assert_eq!(store.clear(), Ok(Usage { count: 2, bytes: 8 }));
        assert_eq!((names(&dir), store.usage()), (vec!["Saga.cbz".to_string()], Usage::default()));
        assert!(dir.join("folder.img").exists());
        // Nor is it an error if there is none
        let none = Store::Cache(DiskCache { dir: dir.join("none"), extension: "img" });
        assert_eq!((none.usage(), none.clear()), (Usage::default(), Ok(Usage::default())));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn backups_go_but_never_the_files_in_use() {
        let dir = temp_dir();
        let kept = ["config.backup-.toml", "config.backup-mine.toml", "config.toml", "history.json", "history.lock"];
        for name in ["config.backup-1.toml", "config.corrupt-1-2.toml", "history.corrupt-3.json"].iter().chain(&kept) {
            fs::write(dir.join(name), "12").unwrap();
        }
        let store = Store::Backups(vec![dir.join("config.toml"), dir.join("history.json")]);
        assert_eq!(store.usage(), Usage { count: 3, bytes: 6 });
        assert_eq!(store.clear(), Ok(Usage { count: 3, bytes: 6 }));
        assert_eq!(names(&dir), kept);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn leftovers_are_not_what_a_download_or_the_user_needs() {
        let root = temp_dir();
        let (stage, out) = (root.join("stage"), root.join("out"));
        let config = AppConfig {
            output_dir: out.to_str().unwrap().into(),
            staging_dir: stage.to_str().unwrap().into(),
            ..AppConfig::default()
        };
        for file in [
            "stage/baxter-1-0/orphan.part",
            "out/baxter-1-1/orphan.part",
            "stage/baxter-1-2/wanted.part",
            "stage/baxter-1-3/works.cbz",
            "stage/baxter-1-4/Saga/old.cbz",
            "stage/kept-1-5/Saga/kept.cbz",
            "stage/baxter-1-6/converting.cbr",
            "out/baxter-comics/a.cbz",
            "out/Saga/a.cbz",
        ] {
            fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            fs::write(root.join(file), "123").unwrap();
        }
        let wanted = Entry { part: Some(stage.join("baxter-1-2/wanted.part")), ..Entry::default() };
        // Under another name by now
        let converting = Entry { part: Some(stage.join("baxter-1-6/a.part")), ..Entry::default() };
        let ours = stage.join(format!("baxter-{}-999999", std::process::id()));
        fs::create_dir(&ours).unwrap();
        let old = Entry { error: Some("Kept /x/baxter-1-4/Saga: full".into()), ..Entry::default() };
        // As a download that runs holds its own
        let works = download::hold(&stage.join("baxter-1-3")).unwrap();
        let store = Store::Leftovers(Box::new(config), vec![wanted, converting, old]);
        assert_eq!(store.usage(), Usage { count: 2, bytes: 6 });
        assert_eq!(store.clear(), Ok(Usage { count: 2, bytes: 6 }));
        let left = names(&root).into_iter().filter(|n| !n.ends_with(".lock")).collect::<Vec<_>>();
        assert_eq!(
            left,
            [
                "out/Saga/a.cbz",
                "out/baxter-comics/a.cbz",
                "stage/baxter-1-2/wanted.part",
                "stage/baxter-1-3/works.cbz",
                "stage/baxter-1-4/Saga/old.cbz",
                "stage/baxter-1-6/converting.cbr",
                "stage/kept-1-5/Saga/kept.cbz"
            ]
        );
        assert!(ours.exists());
        drop(works);
        fs::remove_dir_all(root).unwrap();
    }
}
