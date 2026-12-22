use std::path::PathBuf;

use artifact_core::Digest;
use clap::{Parser, Subcommand};

use crate::commands::push::PushArgs;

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
    Invoke { digest: Digest, payload: String },
    Push(PushArgs),
}

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;
    let cli = Cli::parse();
    match &cli.command {
        Commands::Import { path } => commands::import::run(path).await,
        Commands::Invoke { digest, payload } => commands::invoke::run(digest, payload).await,
        Commands::Push(args) => commands::push::run(args).await,
    }
}
