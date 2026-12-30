mod config;
use clap::Parser;
use noctiforge_protocol::scheduler::scheduler_service_server::SchedulerServiceServer;
use noctiforge_scheduler::service;
use std::{sync::Arc, time::Duration};
use tokio_stream::wrappers::TcpListenerStream;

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
#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;
    let config = config::Config::parse();
    noctiforge_observability::init("scheduler")
        .map_err(|error| color_eyre::eyre::eyre!("Logging initialization failed: {error}"))?;
    let timeout = Duration::from_secs(config.heartbeat_timeout_seconds);
    let registry = service::Workers::new(timeout);
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    let health_registry = Arc::clone(&registry);
    let health =
        noctiforge_observability::health::HealthServer::bind(config.health_listen, move || {
            health_registry.has_live_workers()
        })
        .await?;
    tracing::info!(address = %health.local_addr(), "Scheduler health server listening");
    tracing::info!(address = %listener.local_addr()?, "Scheduler server listening");
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tonic::transport::Server::builder()
        .add_service(
            SchedulerServiceServer::new(service::Service {
                registry: Arc::clone(&registry),
                heartbeat_timeout: timeout,
                invocation_timeout: Duration::from_secs(config.invocation_timeout_seconds),
            })
            // Worker policy is authoritative; heterogeneous Workers may have
            // operator-configured envelope limits above tonic's 4 MiB default.
            .max_decoding_message_size(usize::MAX)
            .max_encoding_message_size(usize::MAX),
        )
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
            let _ = stopped.await;
        });
    let mut server = Box::pin(server);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let mut cleanup = tokio::time::interval(Duration::from_secs(config.cleanup_interval_seconds));
    let result = loop {
        tokio::select! {
            result = &mut server => break result,
            () = &mut shutdown => {
                health.mark_not_ready();
                let _ = stop.send(());
                break tokio::time::timeout(Duration::from_secs(config.shutdown_timeout_seconds), &mut server)
                    .await.unwrap_or_else(|_| {
                        tracing::warn!("Scheduler drain period expired");
                        Ok(())
                    });
            }
            _ = cleanup.tick() => registry.expire(),
        }
    };
    drop(server);
    health.shutdown().await?;
    result?;
    Ok(())
}

#[cfg(test)]
mod tests;
