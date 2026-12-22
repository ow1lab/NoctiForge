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
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::builder()
                .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .with_writer(std::io::stderr)
        .try_init()
        .map_err(|err| color_eyre::eyre::eyre!("Failed to initialize logging: {err}"))?;

    match &cli.command {
        Commands::Import { path } => commands::import::run(path).await,
        Commands::Invoke { digest, payload } => commands::invoke::run(digest, payload).await,
        Commands::Push(args) => commands::push::run(args).await,
    }
}
