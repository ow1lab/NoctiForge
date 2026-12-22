use artifact::{Artifact, artifact::artifact_service_server::ArtifactServiceServer};
use clap::Parser;
use filesystem::FilesystemRepository;
use std::{net::SocketAddr, path::PathBuf, sync::Arc};

#[derive(Parser)]
#[command(version, about = "Filesystem-backed artifact gRPC server")]
struct Cli {
    /// Address on which to serve gRPC requests.
    #[arg(long, default_value = "127.0.0.1:50051")]
    listen: SocketAddr,

    /// Directory in which to store blobs and manifests.
    #[arg(long, default_value = "/var/lib/noctiforge/artifact")]
    storage_path: PathBuf,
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

    let repository = FilesystemRepository::new(cli.storage_path.clone()).await?;
    tracing::info!(storage_path = %cli.storage_path.display(), "Repository initialized");
    let service = Artifact::new(Arc::new(repository));

    let listener = tokio::net::TcpListener::bind(cli.listen).await?;
    tracing::info!(address = %listener.local_addr()?, "Artifact server listening");

    tonic::transport::Server::builder()
        .add_service(ArtifactServiceServer::new(service))
        .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
        .await?;

    tracing::info!("Artifact server stopped");
    Ok(())
}
