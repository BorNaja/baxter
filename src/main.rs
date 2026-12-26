use anyhow::Result;
use baxter::cli::{self, Cli};
use baxter::gui;
use clap::Parser;

fn main() -> Result<()> {
    match Cli::parse().command {
        Some(command) => tokio::runtime::Runtime::new()?.block_on(cli::run(command)),
        // iced brings its own runtime, which cannot be inside another one
        None => gui::run(),
    }
}
