use artifact::{Artifact, artifact::artifact_service_server::ArtifactServiceServer};
use artifact_core::ArtifactReadLimits;
use clap::Parser;
use filesystem::FilesystemRepository;
use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

#[derive(Parser)]
#[command(version, about = "Filesystem-backed artifact gRPC server")]
struct Cli {
    /// Address on which to serve gRPC requests.
    #[arg(long, default_value = "127.0.0.1:50051")]
    listen: SocketAddr,

    /// Independent loopback-only operational HTTP listener.
    #[arg(long, default_value = "127.0.0.1:51051")]
    health_listen: SocketAddr,

    /// Maximum time to drain in-flight requests on shutdown.
    #[arg(long, default_value = "30", value_parser = clap::value_parser!(u64).range(1..))]
    shutdown_timeout_seconds: u64,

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
    noctiforge_observability::init("artifact")
        .map_err(|error| color_eyre::eyre::eyre!("Logging initialization failed: {error}"))?;

    let repository = FilesystemRepository::new(cli.storage_path.clone()).await?;
    repository.initialize().await?;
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

    let health =
        noctiforge_observability::health::HealthServer::bind(cli.health_listen, || true).await?;
    tracing::info!(address = %health.local_addr(), "Artifact health server listening");
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tonic::transport::Server::builder()
        .layer(tower::ServiceBuilder::new().map_response(artifact::transport_response))
        .add_service(
            ArtifactServiceServer::new(service)
                .max_decoding_message_size(Artifact::transport_message_bytes(limits))
                .max_encoding_message_size(Artifact::transport_message_bytes(limits)),
        )
        .serve_with_incoming_shutdown(
            tokio_stream::wrappers::TcpListenerStream::new(listener),
            async {
                let _ = stopped.await;
            },
        );
    let mut server = Box::pin(server);
    let result = tokio::select! {
        result = &mut server => result,
        () = shutdown_signal() => {
            health.mark_not_ready();
            let _ = stop.send(());
            tokio::time::timeout(Duration::from_secs(cli.shutdown_timeout_seconds), &mut server)
                .await.unwrap_or_else(|_| {
                    tracing::warn!("Artifact drain period expired");
                    Ok(())
                })
        }
    };
    drop(server);
    health.shutdown().await?;
    result?;

    tracing::info!("Artifact server stopped");
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut signal) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! { _ = signal.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
