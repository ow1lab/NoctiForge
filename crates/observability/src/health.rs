//! Small loopback-only HTTP/1 operational server, independent of gRPC traffic.

use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use http_body_util::Full;
use hyper::{
    Request, Response, StatusCode, body::Incoming, server::conn::http1, service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::{
    net::TcpListener,
    sync::oneshot,
    task::{JoinHandle, JoinSet},
};

const CONNECTION_LIMIT: usize = 64;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// The listener stays live during application draining, but readiness is revoked
/// before draining starts. Dropping this handle also stops the listener/tasks.
pub struct HealthServer {
    address: SocketAddr,
    ready: Arc<AtomicBool>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<io::Result<()>>>,
}

impl HealthServer {
    /// Bind an independent loopback listener with a local readiness predicate.
    ///
    /// The predicate must be fast, nonblocking, and must not perform remote I/O.
    ///
    /// # Errors
    /// Rejects non-loopback addresses and returns socket binding errors.
    pub async fn bind(
        address: SocketAddr,
        readiness: impl Fn() -> bool + Send + Sync + 'static,
    ) -> io::Result<Self> {
        if !address.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Health listener must use a loopback address",
            ));
        }
        let listener = TcpListener::bind(address).await?;
        let address = listener.local_addr()?;
        let ready = Arc::new(AtomicBool::new(true));
        let enabled = Arc::clone(&ready);
        let readiness = Arc::new(readiness);
        let (stop, mut stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stopped => break,
                    Some(_) = connections.join_next(), if !connections.is_empty() => {},
                    accepted = listener.accept(), if connections.len() < CONNECTION_LIMIT => {
                        let (socket, _) = accepted?;
                        let ready = Arc::clone(&enabled);
                        let readiness = Arc::clone(&readiness);
                        connections.spawn(async move {
                            let service = service_fn(move |request: Request<Incoming>| {
                                let is_ready = ready.load(Ordering::Acquire);
                                let response = match request.uri().path() {
                                    "/healthz" => response(StatusCode::OK, "ok\n"),
                                    "/readyz" if is_ready && readiness() => response(StatusCode::OK, "ready\n"),
                                    "/readyz" => response(StatusCode::SERVICE_UNAVAILABLE, "not ready\n"),
                                    _ => response(StatusCode::NOT_FOUND, "not found\n"),
                                };
                                async move { Ok::<_, Infallible>(response) }
                            });
                            let mut builder = http1::Builder::new();
                            builder.keep_alive(false)
                                .max_headers(32)
                                .max_buf_size(8192)
                                .timer(TokioTimer::new())
                                .header_read_timeout(REQUEST_TIMEOUT);
                            let _ = tokio::time::timeout(
                                REQUEST_TIMEOUT,
                                builder.serve_connection(TokioIo::new(socket), service),
                            ).await;
                        });
                    }
                }
            }
            drop(listener);
            while connections.join_next().await.is_some() {}
            Ok(())
        });
        Ok(Self {
            address,
            ready,
            stop: Some(stop),
            task: Some(task),
        })
    }

    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.address
    }

    pub fn mark_not_ready(&self) {
        self.ready.store(false, Ordering::Release);
    }

    /// Stop accepting probes and wait for bounded in-flight connections.
    ///
    /// # Errors
    /// Returns listener errors or an unexpected health task failure.
    pub async fn shutdown(mut self) -> io::Result<()> {
        self.mark_not_ready();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.as_mut() {
            task.await.map_err(io::Error::other)??;
        }
        self.task.take();
        Ok(())
    }
}

impl Drop for HealthServer {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

fn response(status: StatusCode, body: &'static str) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

#[cfg(test)]
mod tests;
