mod config;
mod error;
mod scheduler;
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
        .layer(tower::ServiceBuilder::new().map_response(error::transport_response))
        .add_service(
            WorkerServiceServer::new(service::Service::new(Arc::clone(&worker)))
                // Routing digest and nested-message tags are outside the invocation cap.
                .max_decoding_message_size(worker.request_limit().saturating_add(128))
                .max_encoding_message_size(worker.response_limit()),
        )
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
    noctiforge_observability::init("worker")
        .map_err(|error| color_eyre::eyre::eyre!("Logging initialization failed: {error}"))?;
    let registration = if let Some(endpoint) = &config.scheduler_endpoint {
        let worker_id = config
            .worker_id
            .clone()
            .filter(|id| {
                !id.is_empty() && id.len() <= 128
                    && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            })
            .ok_or_else(|| {
                color_eyre::eyre::eyre!("--worker-id must contain 1–128 ASCII letters, digits, '.', '_' or '-' with scheduler connectivity")
            })?;
        let advertised = config.advertise_endpoint.clone().ok_or_else(|| {
            color_eyre::eyre::eyre!("--advertise-endpoint is required with scheduler connectivity")
        })?;
        tonic::transport::Endpoint::from_shared(advertised.clone())?;
        Some(scheduler::Registration {
            endpoint: tonic::transport::Endpoint::from_shared(endpoint.clone())?
                .connect_timeout(Duration::from_secs(3)),
            worker_id,
            advertise_endpoint: advertised,
            maximum: config.max_concurrency,
            interval: Duration::from_secs(config.heartbeat_interval_seconds),
        })
    } else {
        None
    };
    let policy = if let Some(path) = &config.resource_policy {
        worker::WorkerPolicy::from_yaml(&tokio::fs::read_to_string(path).await?)?
    } else {
        worker::WorkerPolicy::default()
    };
    let local = FilesystemRepository::new(config.storage_path.clone()).await?;
    local.initialize().await?;
    let local = Arc::new(local);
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
    let worker = Arc::new(Worker::with_policy(
        InstancePool::new(Arc::new(registry), pool_config),
        resolver,
        policy,
    )?);
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    let health =
        noctiforge_observability::health::HealthServer::bind(config.health_listen, || true).await?;
    tracing::info!(address = %health.local_addr(), "Worker health server listening");
    tracing::info!(address = %listener.local_addr()?, "Worker server listening");
    let (stop_registration, stopped) = tokio::sync::watch::channel(false);
    let registration_task = registration
        .map(|registration| tokio::spawn(registration.run(Arc::clone(&worker), stopped)));
    let result = serve(
        listener,
        worker,
        interval,
        Duration::from_secs(config.shutdown_timeout_seconds),
        async {
            shutdown_signal().await;
            health.mark_not_ready();
            stop_registration.send_replace(true);
        },
    )
    .await;
    health.mark_not_ready();
    stop_registration.send_replace(true);
    if let Some(task) = registration_task {
        let _ = task.await;
    }
    health.shutdown().await?;
    result?;
    Ok(())
}

#[cfg(test)]
mod cluster_tests;
#[cfg(test)]
mod tests;
