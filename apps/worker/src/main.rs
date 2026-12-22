mod config;
mod error;
mod service;

use std::{sync::Arc, time::Duration};

use artifact_core::{ArtifactRepository, ArtifactResolver};
use artifact_remote::RemoteRepository;
use clap::Parser;
use filesystem::FilesystemRepository;
use noctiforge_protocol::worker::worker_service_server::WorkerServiceServer;
use runtime_core::RuntimeKind;
use runtime_wasm::WasmEngine;
use tokio_stream::wrappers::TcpListenerStream;
use worker::{pool::InstancePool, registry::RuntimeRegistry, worker::Worker};

/// Serve until shutdown, drain requests within the grace period, then clean up.
async fn serve(
    listener: tokio::net::TcpListener,
    worker: Arc<Worker>,
    cleanup_interval: Duration,
    grace: Duration,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<(), tonic::transport::Error> {
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tonic::transport::Server::builder()
        .add_service(WorkerServiceServer::new(service::Service::new(Arc::clone(
            &worker,
        ))))
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
            let _ = stopped.await;
        });
    let mut server = Box::pin(server);
    tokio::pin!(shutdown);
    let mut cleanup = tokio::time::interval(cleanup_interval);
    let result = loop {
        tokio::select! {
            result = &mut server => break result,
            () = &mut shutdown => {
                let _ = stop.send(());
                break tokio::time::timeout(grace, &mut server).await.unwrap_or_else(|_| {
                    tracing::warn!("Worker drain period expired");
                    Ok(())
                });
            }
            _ = cleanup.tick() => worker.cleanup_idle().await,
        }
    };
    // Dropping the server cancels any remaining request futures.
    drop(server);
    if tokio::time::timeout(grace, worker.shutdown())
        .await
        .is_err()
    {
        tracing::warn!("Worker instance shutdown period expired");
    }
    result
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    result = tokio::signal::ctrl_c() => {
                        if let Err(error) = result { tracing::error!(%error, "SIGINT handler failed"); }
                    }
                    _ = terminate.recv() => {}
                }
            }
            Err(error) => tracing::error!(%error, "SIGTERM handler failed"),
        }
    }
    #[cfg(not(unix))]
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "Shutdown handler failed");
    }
}

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;
    let config = config::Config::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::builder()
                .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .with_writer(std::io::stderr)
        .try_init()
        .map_err(|error| color_eyre::eyre::eyre!("Logging initialization failed: {error}"))?;
    let local = Arc::new(FilesystemRepository::new(config.storage_path.clone()).await?);
    let pool_config = config.pool()?;
    let remote = config
        .remote
        .map(|endpoint| -> Arc<dyn ArtifactRepository> {
            Arc::new(RemoteRepository::new(endpoint))
        });
    let resolver = Arc::new(ArtifactResolver::new(local, remote));
    let mut registry = RuntimeRegistry::default();
    registry.register(RuntimeKind::Wasm, WasmEngine::default());
    let interval = pool_config.cleanup_interval;
    let worker = Arc::new(Worker::new(
        InstancePool::new(Arc::new(registry), pool_config),
        resolver,
    ));
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    tracing::info!(address = %listener.local_addr()?, "Worker server listening");
    serve(
        listener,
        worker,
        interval,
        Duration::from_secs(config.shutdown_timeout_seconds),
        shutdown_signal(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
