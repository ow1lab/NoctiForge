use artifact::{Artifact, artifact::artifact_service_server::ArtifactServiceServer};
use artifact_core::ArtifactReadLimits;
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

    /// Maximum serialized manifest size in bytes.
    #[arg(long, default_value_t = 65_536)]
    manifest_bytes: usize,

    /// Maximum stored blob size in bytes (compressed or raw).
    #[arg(long, default_value_t = 16_777_216)]
    blob_bytes: usize,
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
    let limits = ArtifactReadLimits {
        manifest_bytes: cli.manifest_bytes,
        blob_bytes: cli.blob_bytes,
    };
    if limits.manifest_bytes == 0
        || limits.blob_bytes == 0
        || limits
            .manifest_bytes
            .checked_add(limits.blob_bytes)
            .and_then(|bytes| bytes.checked_add(128))
            .is_none()
    {
        return Err(color_eyre::eyre::eyre!(
            "Artifact size limits must be positive and representable"
        ));
    }
    let service = Artifact::with_limits(Arc::new(repository), limits);

    let listener = tokio::net::TcpListener::bind(cli.listen).await?;
    tracing::info!(address = %listener.local_addr()?, "Artifact server listening");

    tonic::transport::Server::builder()
        .layer(tower::ServiceBuilder::new().map_response(artifact::transport_response))
        .add_service(
            ArtifactServiceServer::new(service)
                .max_decoding_message_size(Artifact::transport_message_bytes(limits))
                .max_encoding_message_size(Artifact::transport_message_bytes(limits)),
        )
        .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
        .await?;

    tracing::info!("Artifact server stopped");
    Ok(())
}
