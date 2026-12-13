use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::Commands::Import;

mod commands;

#[derive(Parser)]
#[command(version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Import { path: PathBuf },
}

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;
    let cli = Cli::parse();
    match &cli.command {
        Import { path } => commands::import::run(path).await,
    }
}
