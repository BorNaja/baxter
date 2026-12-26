use anyhow::Result;
use baxter::cli::{self, Cli};
use clap::Parser;

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Some(command) => cli::run(command).await,
        None => {
            println!("The GUI is not wired up yet. See `baxter --help` for the commands.");
            Ok(())
        }
    }
}
