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
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::builder()
                .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .with_writer(std::io::stderr)
        .try_init()
        .map_err(|error| color_eyre::eyre::eyre!("Logging initialization failed: {error}"))?;
    let timeout = Duration::from_secs(config.heartbeat_timeout_seconds);
    let registry = service::Workers::new(timeout);
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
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
    tokio::pin!(server);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let mut cleanup = tokio::time::interval(Duration::from_secs(config.cleanup_interval_seconds));
    loop {
        tokio::select! {
            result = &mut server => { result?; break; }
            () = &mut shutdown => {
                let _ = stop.send(());
                if let Ok(result) = tokio::time::timeout(Duration::from_secs(config.shutdown_timeout_seconds), &mut server).await {
                    result?;
                } else {
                    tracing::warn!("Scheduler drain period expired");
                }
                break;
            }
            _ = cleanup.tick() => registry.expire(),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
