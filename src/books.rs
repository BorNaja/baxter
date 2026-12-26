//! The checklist of the books on one page, for a download that waits for the
//! choice.

use crate::comicvine::ComicVine;
use crate::download::{DownloadOptions, DownloadTask};
use crate::scraper::DownloadGroup;
use std::sync::Arc;

pub struct BookPicker {
    /// The download that waits
    pub id: u64,
    pub title: String,
    pub groups: Vec<DownloadGroup>,
    /// For each group
    pub ticked: Vec<bool>,
}

impl BookPicker {
    /// Nothing is ticked: pages list the same story in several formats
    pub fn new(task: &DownloadTask) -> Self {
        let groups = task.groups.clone();
        Self { id: task.id, title: task.title.clone(), ticked: vec![false; groups.len()], groups }
    }

    /// Tick all, or none if all are ticked
    pub fn toggle_all(&mut self) {
        let all = self.ticked.iter().all(|t| *t);
        self.ticked.fill(!all);
    }

    /// The titles of the ticked books, for [`split`]
    pub fn chosen(&self) -> Vec<String> {
        self.groups.iter().zip(&self.ticked).filter(|(_, t)| **t).map(|(g, _)| g.title.clone()).collect()
    }
}

/// A download for each of `books`, to take the place of `page`, which waited for the
/// choice. The ids after the first are counted on from `last_id`.
pub fn split(page: &DownloadTask, books: Vec<String>, last_id: &mut u64, vine: Option<&ComicVine>) -> Vec<DownloadTask> {
    let task = |(n, book): (usize, String)| {
        // The first takes over the entry in the history
        let id = if n == 0 {
            page.id
        } else {
            *last_id += 1;
            *last_id
        };
        // The settings it was queued with, but cancelled and resumed on its own
        let mut options =
            DownloadOptions { book: Some(book.clone()), keep_partial: Arc::default(), resume: None, ..page.options.clone() };
        for lookup in [&mut options.tag, &mut options.series].into_iter().flatten() {
            lookup.picked = None;
        }
        DownloadTask::queued(id, book, page.url.clone(), options, vine)
    };
    books.into_iter().enumerate().map(task).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::files_in;
    use crate::download::tests::{into_dir, temp_dir, two_books};
    use crate::download::{DownloadStatus, Outcome, download_comic, http_client};
    use crate::scraper::get_download_groups;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn ticked_books_become_downloads_of_their_own() {
        let (dir, base) = (temp_dir(), two_books(false).await);
        let client = http_client().unwrap();
        let mut page = DownloadTask::queued(1, "Saga".into(), base.clone(), into_dir(&dir), None);
        page.groups = get_download_groups(&client, &base).await.unwrap();

        let mut picker = BookPicker::new(&page);
        assert_eq!((picker.id, picker.ticked.as_slice()), (1, &[false, false][..]));
        assert!(picker.chosen().is_empty());
        picker.ticked[1] = true;
        assert_eq!(picker.chosen(), ["Saga Book 3 (2019)"]);
        // The rest is ticked before all are cleared
        picker.toggle_all();
        assert_eq!(picker.ticked, [true, true]);
        picker.toggle_all();
        assert_eq!(picker.ticked, [false, false]);
        picker.toggle_all();

        let mut last_id = 7;
        let tasks = split(&page, picker.chosen(), &mut last_id, None);
        let list: Vec<_> = tasks.iter().map(|t| (t.id, t.title.as_str())).collect();
        assert_eq!((list, last_id), (vec![(1, "Saga Book 1 (2014)"), (8, "Saga Book 3 (2019)")], 8));
        assert!(!Arc::ptr_eq(&tasks[0].options.keep_partial, &tasks[1].options.keep_partial));
        for task in &tasks {
            assert_eq!(task.status, DownloadStatus::Pending);
            let (_cancel, cancelled) = oneshot::channel();
            let outcome = download_comic(&client, &task.url, &task.title, &task.options, cancelled, &|_| {}).await;
            assert!(matches!(outcome, Ok(Outcome::Saved(_))));
        }
        assert_eq!(files_in(&dir).len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
