//! Orders of a list of comics, by the year and size that the listing gives for them.

use crate::filter;
use crate::scraper::ComicResult;
use std::cmp::Reverse;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum SortBy {
    /// As the site lists them
    #[default]
    Default,
    YearNewest,
    YearOldest,
    SizeLargest,
    SizeSmallest,
}

impl SortBy {
    pub const ALL: [Self; 5] = [Self::Default, Self::YearNewest, Self::YearOldest, Self::SizeLargest, Self::SizeSmallest];

    /// Comics that do not say it go last either way, and those that are equal stay in the order they are in
    pub fn sort(self, comics: &mut [ComicResult]) {
        match self {
            Self::Default => {}
            Self::YearNewest => comics.sort_by_cached_key(|c| known_first(years(c).map(|(_, last)| Reverse(last)))),
            Self::YearOldest => comics.sort_by_cached_key(|c| known_first(years(c).map(|(first, _)| first))),
            Self::SizeLargest => comics.sort_by_cached_key(|c| known_first(bytes(c).map(Reverse))),
            Self::SizeSmallest => comics.sort_by_cached_key(|c| known_first(bytes(c))),
        }
    }
}

fn known_first<T>(key: Option<T>) -> (bool, Option<T>) {
    (key.is_none(), key)
}

/// The first and last year of "2012" or "1975-2007"
fn years(comic: &ComicResult) -> Option<(u32, u32)> {
    // In brackets, as titles have them
    filter::years(&format!("({})", comic.year.as_ref()?))
}

/// The bytes of a size such as "6.5 GB"
fn bytes(comic: &ComicResult) -> Option<u64> {
    let size = comic.size.as_ref()?.to_uppercase();
    let at = size.find(|c: char| c.is_ascii_alphabetic())?;
    let (amount, unit) = (size[..at].trim(), &size[at..]);
    let unit: u64 = match unit {
        "KB" => 1 << 10,
        "MB" => 1 << 20,
        "GB" => 1 << 30,
        "TB" => 1 << 40,
        _ => return None,
    };
    // "1,024 MB", but also "1,5 GB"
    let thousands = amount.split(',').skip(1).all(|part| part.split('.').next().is_some_and(|digits| digits.len() == 3));
    let amount: f64 = amount.replace(',', if thousands { "" } else { "." }).parse().ok()?;
    Some((amount * unit as f64) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The places in the list that comics with these years and sizes come from, once sorted
    fn sorted(by: SortBy, facts: &[(&str, &str)]) -> Vec<usize> {
        let some = |fact: &str| (!fact.is_empty()).then(|| fact.to_string());
        let comic = |(n, (year, size)): (usize, &(&str, &str))| ComicResult {
            year: some(year),
            size: some(size),
            page_url: n.to_string(),
            ..ComicResult::default()
        };
        let mut comics: Vec<_> = facts.iter().enumerate().map(comic).collect();
        by.sort(&mut comics);
        comics.iter().map(|c| c.page_url.parse().unwrap()).collect()
    }

    #[test]
    fn every_order_puts_unknown_last_and_keeps_equal_ones_as_they_were() {
        let comics =
            [("", "70 MB"), ("2020", ""), ("1999", "1.2 GB"), ("2020", "900 KB"), ("", ""), ("2026", "70 MB"), ("2020", "2 GB")];
        for (by, order) in [
            (SortBy::Default, [0, 1, 2, 3, 4, 5, 6]),
            (SortBy::YearNewest, [5, 1, 3, 6, 2, 0, 4]),
            (SortBy::YearOldest, [2, 1, 3, 6, 5, 0, 4]),
            (SortBy::SizeLargest, [6, 2, 0, 5, 3, 1, 4]),
            (SortBy::SizeSmallest, [3, 0, 5, 2, 6, 1, 4]),
        ] {
            assert_eq!(sorted(by, &comics), order, "{by:?}");
        }
    }

    #[test]
    fn a_range_counts_with_its_end_if_newest_and_its_start_if_oldest() {
        for range in ["1975-2007", "1975 – 2007"] {
            let comics = [("2006", ""), (range, ""), ("2008", ""), ("1976", ""), ("1974", "")];
            assert_eq!(sorted(SortBy::YearNewest, &comics), [2, 1, 0, 3, 4], "{range}");
            assert_eq!(sorted(SortBy::YearOldest, &comics), [4, 1, 3, 0, 2], "{range}");
        }
    }

    #[test]
    fn sizes_are_read_as_the_site_writes_them() {
        let of = |size: &str| bytes(&ComicResult { size: Some(size.into()), ..ComicResult::default() });
        for (size, expected) in [
            ("900 KB", Some(900 << 10)),
            ("70 MB", Some(70 << 20)),
            ("70MB", Some(70 << 20)),
            ("6.5 gb", Some(13 << 29)),
            ("6,5 GB", Some(13 << 29)),
            ("1,024 MB", Some(1 << 30)),
            ("1,024.5 MB", Some(2049 << 19)),
            ("1 TB", Some(1 << 40)),
            ("- MB", None),
            ("1.2.3 MB", None),
            ("70", None),
        ] {
            assert_eq!(of(size), expected, "{size}");
        }
    }
}
