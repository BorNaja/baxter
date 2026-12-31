//! Page Peek: the pages of a finished download's `.cbz` files, read and decoded
//! one at a time in background threads.

use crate::cbz::{self, Cbz, Page, PageInfo};
use crate::download::{DownloadStatus, DownloadTask};
use crate::naming::has_extension;
use anyhow::{Context, Result, bail};
use image::DynamicImage;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::task::spawn_blocking;

/// The `.cbz` files of a download in reading order, or why there is nothing to see. Whether
/// they are still there is up to [`present`].
pub fn files(task: &DownloadTask) -> Result<Vec<PathBuf>> {
    let saved = task.saved.as_ref().filter(|_| task.status == DownloadStatus::Completed);
    let saved = saved.context("Page Peek needs a completed download")?;
    let mut files: Vec<PathBuf> = saved.paths.iter().filter(|p| has_extension(p, &["cbz"])).cloned().collect();
    if files.is_empty() {
        bail!("Page Peek only reads .cbz files, and this download has none");
    }
    files.sort_by(|a, b| cbz::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    Ok(files)
}

/// Those of `files` that are still there. Blocks, for long if they are on a drive that sleeps.
pub fn present(mut files: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    files.retain(|f| f.is_file());
    if files.is_empty() {
        bail!("The files are no longer here (moved, or deleted after a sync)");
    }
    Ok(files)
}

/// A page ready to be shown
#[derive(Default)]
pub struct Shown {
    /// As turned by its EXIF data. None if not even the header can be read.
    pub info: Option<PageInfo>,
    /// Why the page does not decode
    pub error: Option<String>,
    /// In full size; None after an error
    pub image: Option<DynamicImage>,
}

/// An open `.cbz`. Clones share the file, which one page at a time is read from.
#[derive(Clone)]
pub struct Peek {
    book: Arc<Mutex<Cbz>>,
    /// In reading order, with their names and sizes in bytes
    pub pages: Arc<[Page]>,
}

impl Peek {
    /// Fails if the file is no zip, or has no pages
    pub async fn open(path: PathBuf) -> Result<Self> {
        let book = spawn_blocking(move || Cbz::open(&path)).await??;
        if book.pages().is_empty() {
            bail!("no images in it");
        }
        Ok(Self { pages: book.pages().into(), book: Arc::new(Mutex::new(book)) })
    }

    /// Read, check and decode the page at `index`
    pub async fn page(&self, index: usize) -> Shown {
        let failed = |why: &str| Shown { error: Some(why.into()), ..Shown::default() };
        let Some(page) = self.pages.get(index).cloned() else { return failed("no such page") };
        let book = self.book.clone();
        spawn_blocking(move || decode(&book, &page)).await.unwrap_or_else(|_| failed("decoding crashed"))
    }

    /// The page at `index`, at most this large, if it decodes
    pub async fn thumbnail(&self, index: usize, width: u32, height: u32) -> Option<DynamicImage> {
        let (page, book) = (self.pages.get(index)?.clone(), self.book.clone());
        spawn_blocking(move || Some(decode(&book, &page).image?.thumbnail(width, height))).await.ok()?
    }
}

fn decode(book: &Mutex<Cbz>, page: &Page) -> Shown {
    let mut shown = Shown::default();
    // Unlocked again before the slow part
    let data = book.lock().unwrap_or_else(PoisonError::into_inner).read(page);
    let decoded = data.and_then(|data| {
        shown.info = cbz::header(&data).ok();
        cbz::decode(&data)
    });
    match decoded {
        Ok(cbz::Decoded { image, .. }) => {
            if let Some(info) = &mut shown.info {
                (info.width, info.height) = (image.width(), image.height());
            }
            shown.image = Some(image);
        }
        Err(e) => shown.error = Some(format!("{e:#}")),
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::zip_of;
    use crate::cbz::tests::page;
    use crate::download::{Saved, tests::temp_dir};
    use image::ImageFormat;
    use std::fs;
    use std::path::Path;

    /// A completed download of these files
    fn task(dir: &Path, files: &[(&str, &[u8])]) -> DownloadTask {
        let paths = files.iter().map(|(name, bytes)| {
            fs::write(dir.join(name), bytes).unwrap();
            dir.join(name)
        });
        let saved = Saved { size: 1, folder: dir.into(), files: None, note: None, paths: paths.collect() };
        let mut task = DownloadTask::new(1, "Saga".into(), "u".into());
        (task.status, task.saved) = (DownloadStatus::Completed, Some(saved));
        task
    }

    #[test]
    fn lists_files_or_says_why_there_are_none() {
        let dir = temp_dir();
        let files = |task: &DownloadTask| files(task).and_then(present);
        let why = |task: &DownloadTask| files(task).unwrap_err().to_string();
        assert!(why(&task(&dir, &[("a.cbr", b"Rar!")])).contains("only reads .cbz"));
        let mut both = task(&dir, &[("v10.cbz", b""), ("v2.cbz", b""), ("a.cb7", b"7z")]);
        assert_eq!(files(&both).unwrap(), [dir.join("v2.cbz"), dir.join("v10.cbz")]);
        fs::remove_file(dir.join("v2.cbz")).unwrap();
        assert_eq!(files(&both).unwrap(), [dir.join("v10.cbz")]);
        fs::remove_file(dir.join("v10.cbz")).unwrap();
        assert!(why(&both).contains("no longer here"));
        both.status = DownloadStatus::Failed;
        assert!(why(&both).contains("completed"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn reads_pages_and_says_what_is_wrong_with_them() {
        let dir = temp_dir();
        let path = dir.join("a.cbz");
        let jpg = page(90, 140, ImageFormat::Jpeg);
        fs::write(&path, zip_of(&[("10.jpg", &jpg[..jpg.len() / 2]), ("2.jpg", &jpg), ("11.jpg", b"junk")])).unwrap();
        let peek = Peek::open(path).await.unwrap();
        let listed: Vec<_> = peek.pages.iter().map(|p| (p.name.as_str(), p.size)).collect();
        assert_eq!(listed, [("2.jpg", jpg.len() as u64), ("10.jpg", jpg.len() as u64 / 2), ("11.jpg", 4)]);

        let info = PageInfo { width: 90, height: 140, format: ImageFormat::Jpeg };
        let shown = peek.page(0).await;
        assert_eq!((shown.info, shown.error), (Some(info), None));
        assert_eq!(shown.image.map(|i| (i.width(), i.height())), Some((90, 140)));

        let small = peek.thumbnail(0, 45, 100).await.map(|i| (i.width(), i.height()));
        assert_eq!(small, Some((45, 70)));
        assert!(peek.thumbnail(1, 45, 100).await.is_none() && peek.thumbnail(3, 45, 100).await.is_none());

        let cut = peek.page(1).await;
        assert!(cut.info == Some(info) && cut.image.is_none() && cut.error.unwrap().contains("truncated JPEG"));
        let junk = peek.page(2).await;
        assert!(junk.info.is_none() && junk.image.is_none() && junk.error.is_some());
        assert!(peek.page(3).await.error.is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn rejects_files_without_pages() {
        let dir = temp_dir();
        for (bytes, why) in [(b"junk".to_vec(), "not a zip"), (zip_of(&[("ComicInfo.xml", b"x")]), "no images")] {
            fs::write(dir.join("b.cbz"), bytes).unwrap();
            let error = Peek::open(dir.join("b.cbz")).await.err().unwrap();
            assert!(format!("{error:#}").contains(why));
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
