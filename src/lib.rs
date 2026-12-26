//! The engine of Baxter: search, downloads, archives, metadata and sync, without
//! any user interface.

pub mod archive;
pub mod books;
pub mod cbz;
pub mod cli;
pub mod comicinfo;
pub mod comicvine;
pub mod config;
pub mod container;
pub mod covers;
pub mod diskcache;
pub mod download;
pub mod filter;
pub mod history;
pub mod info;
pub mod komga;
pub mod naming;
pub mod notify;
pub mod overrides;
pub mod ownership;
pub mod peek;
pub mod postprocess;
pub mod rsync;
pub mod scraper;
