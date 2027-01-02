//! The engine of baxter: search, downloads, archives, metadata and sync, and
//! the GUI on top of it, which the rest does not depend on.

pub mod archive;
pub mod books;
pub mod cbz;
pub mod comicinfo;
pub mod comicvine;
pub mod config;
pub mod container;
pub mod covers;
pub mod diskcache;
pub mod download;
pub mod filter;
pub mod gui;
pub mod history;
pub mod info;
pub mod komga;
pub mod naming;
pub mod notify;
pub mod ownership;
pub mod peek;
pub mod postprocess;
pub mod process;
pub mod rsync;
pub mod scraper;
pub mod segmented;
pub mod signals;
pub mod sort;
pub mod storage;
#[cfg(test)]
mod version;
