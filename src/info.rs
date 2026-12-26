//! What ComicVine knows about one comic: its matches, the details of the first,
//! and the series folder of a download. The details on the comic's own page come
//! from [`crate::scraper::get_details`].

use crate::comicvine::{self, ComicVine, ComicVineMatch, MergedMetadata};
use crate::download::Lookup;
use crate::scraper::ComicResult;
use anyhow::Result;

/// What is known from ComicVine about one page, to be kept for the session
#[derive(Default)]
pub struct VineState {
    /// The chosen or best one first
    pub matches: Vec<ComicVineMatch>,
    /// Of the first match
    pub meta: Option<MergedMetadata>,
    pub loading: bool,
    /// Why there is nothing, in a few words
    pub note: Option<String>,
    /// Only the answer to the last request counts
    request: u64,
}

pub struct VineAnswer {
    pub matches: Vec<ComicVineMatch>,
    pub meta: Option<MergedMetadata>,
}

impl VineState {
    /// Before a [`lookup`]. Its answer is to come with the same `request`; the
    /// matches known so far stay until then.
    pub fn start(&mut self, request: u64) {
        *self = Self { matches: std::mem::take(&mut self.matches), loading: true, request, ..Self::default() };
    }

    /// Take in the answer to `request`, unless another was started since
    pub fn finish(&mut self, request: u64, result: Result<VineAnswer>) {
        if self.request != request {
            return;
        }
        self.loading = false;
        match result {
            Ok(answer) => {
                self.note = answer.matches.is_empty().then(|| "No ComicVine match".to_string());
                self.matches = answer.matches;
                self.meta = answer.meta;
            }
            Err(e) => self.note = Some(format!("{e:#}")),
        }
    }
}

/// The matches of `comic`, and the details of the first
pub async fn lookup(vine: &ComicVine, comic: &ComicResult) -> Result<VineAnswer> {
    let parsed = comicvine::parse_title(&comic.title);
    let matches = vine.ranked(&parsed, comicvine::publisher_hint(&comic.page_url)).await?;
    let meta = match matches.first() {
        Some(found) => Some(vine.metadata(&parsed, found).await?),
        None => None,
    };
    Ok(VineAnswer { matches, meta })
}

/// The series folder of all these titles, or None if they do not share one
pub async fn shared_folder(lookups: &[(Lookup, String)]) -> Option<String> {
    let mut shared = None;
    for (lookup, title) in lookups {
        let folder = lookup.folder(title).await?;
        if shared.get_or_insert_with(|| folder.clone()) != &folder {
            return None;
        }
    }
    shared
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comicvine::tests::mock;

    fn saga() -> ComicResult {
        ComicResult { title: "Saga #3 (2012)".into(), page_url: "http://127.0.0.1:1/".into(), ..ComicResult::default() }
    }

    #[tokio::test]
    async fn finds_matches_and_follows_the_users_choice() {
        let (vine, _) = mock("200 OK").await;
        let mut state = VineState::default();
        state.start(1);
        assert!(state.loading);
        state.finish(1, lookup(&vine, &saga()).await);
        assert!(!state.loading && state.note.is_none() && state.meta.is_some());
        assert_eq!(state.matches[0].volume_id, 1);

        let parsed = comicvine::parse_title(&saga().title);
        let second = state.matches[1].clone();
        vine.overrides.lock().unwrap().set(&parsed, &second).unwrap();
        assert_eq!(lookup(&vine, &saga()).await.unwrap().matches[0].volume_id, second.volume_id);
        vine.overrides.lock().unwrap().clear(&parsed).unwrap();
        assert_eq!(lookup(&vine, &saga()).await.unwrap().matches[0].volume_id, 1);
    }

    #[test]
    fn only_the_answer_to_the_last_request_counts() {
        let none = || Ok(VineAnswer { matches: Vec::new(), meta: None });
        let mut state = VineState::default();
        state.start(1);
        state.start(2);
        state.finish(1, none());
        assert!(state.loading && state.note.is_none());
        state.finish(2, none());
        assert_eq!((state.loading, state.note.as_deref()), (false, Some("No ComicVine match")));
        state.start(3);
        state.finish(3, Err(anyhow::anyhow!("offline")));
        assert_eq!(state.note.as_deref(), Some("offline"));
    }

    #[tokio::test]
    async fn a_folder_is_shared_or_none() {
        let (vine, _) = mock("200 OK").await;
        let of = |title: &str| (Lookup::new(vine.clone(), ""), title.to_string());
        let same = [of("Saga #3 (2012)"), of("Saga #4 (2012)")];
        assert_eq!(shared_folder(&same).await.as_deref(), Some("Saga (2012)"));
        // Of a weekly pack there is none
        assert_eq!(shared_folder(&[of("Saga #3 (2012)"), of("DC Week+ (2024.05.01)")]).await, None);
        assert_eq!(shared_folder(&[]).await, None);
    }
}
