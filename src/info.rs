//! What ComicVine knows about one comic: its matches and the details of the first. The details on the comic's own page come
//! from [`crate::scraper::get_details`].

use crate::comicvine::{self, ComicVine, ComicVineMatch, MergedMetadata};
use crate::scraper::ComicResult;
use anyhow::Result;

/// What is known from ComicVine about one page, to be kept for the session
#[derive(Default)]
pub struct VineState {
    /// The best one first
    pub matches: Vec<ComicVineMatch>,
    /// Of the first match
    pub meta: Option<MergedMetadata>,
    pub loading: bool,
    /// Why there is nothing, in a few words
    pub note: Option<String>,
    /// Only the answer to the last request counts
    request: u64,
}

#[derive(Clone)]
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

    /// Whether the answer to `request` is still to come
    pub fn awaits(&self, request: u64) -> bool {
        self.loading && self.request == request
    }

    /// Take in the answer to `request`, unless another was started since
    pub fn finish(&mut self, request: u64, result: Result<VineAnswer>) {
        if !self.awaits(request) {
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
    let matches = vine.search(&parsed, comicvine::publisher_hint(&comic.page_url)).await?;
    let meta = match matches.first() {
        Some(found) => Some(vine.metadata(&parsed, found).await?),
        None => None,
    };
    Ok(VineAnswer { matches, meta })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comicvine::tests::mock;

    fn saga() -> ComicResult {
        ComicResult { title: "Saga #3 (2012)".into(), page_url: "http://127.0.0.1:1/".into(), ..ComicResult::default() }
    }

    #[tokio::test]
    async fn finds_matches_and_their_details() {
        let (vine, _) = mock("200 OK").await;
        let mut state = VineState::default();
        state.start(1);
        assert!(state.loading);
        state.finish(1, lookup(&vine, &saga()).await);
        assert!(!state.loading && state.note.is_none() && state.meta.is_some());
        assert_eq!(state.matches[0].volume_id, 1);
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
}
