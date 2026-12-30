#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

async fn probe(address: SocketAddr, path: &str) -> String {
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket
        .write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(3), socket.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    response
}

#[tokio::test]
async fn liveness_is_independent_from_readiness_and_shutdown_revokes_readiness() {
    let ready = Arc::new(AtomicBool::new(false));
    let state = Arc::clone(&ready);
    let server = HealthServer::bind("127.0.0.1:0".parse().unwrap(), move || {
        state.load(Ordering::Acquire)
    })
    .await
    .unwrap();
    let address = server.local_addr();
    assert!(probe(address, "/healthz").await.starts_with("HTTP/1.1 200"));
    let unavailable = probe(address, "/readyz").await;
    assert!(unavailable.starts_with("HTTP/1.1 503"));
    assert!(unavailable.ends_with("not ready\n"));
    ready.store(true, Ordering::Release);
    assert!(probe(address, "/readyz").await.starts_with("HTTP/1.1 200"));
    assert!(probe(address, "/missing").await.starts_with("HTTP/1.1 404"));
    server.mark_not_ready();
    assert!(probe(address, "/healthz").await.starts_with("HTTP/1.1 200"));
    assert!(probe(address, "/readyz").await.starts_with("HTTP/1.1 503"));
    server.shutdown().await.unwrap();
    assert!(TcpStream::connect(address).await.is_err());
}

#[tokio::test]
async fn listener_rejects_non_loopback_bind_addresses() {
    assert!(
        HealthServer::bind("0.0.0.0:0".parse().unwrap(), || true)
            .await
            .is_err()
    );
    assert!(
        HealthServer::bind("[::]:0".parse().unwrap(), || true)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn slow_incomplete_requests_time_out_and_shutdown_is_bounded() {
    let server = HealthServer::bind("127.0.0.1:0".parse().unwrap(), || true)
        .await
        .unwrap();
    let mut socket = TcpStream::connect(server.local_addr()).await.unwrap();
    socket
        .write_all(b"GET /healthz HTTP/1.1\r\n")
        .await
        .unwrap();
    // Give the listener an opportunity to accept and start its request deadline.
    tokio::task::yield_now().await;
    tokio::time::timeout(Duration::from_secs(3), server.shutdown())
        .await
        .unwrap()
        .unwrap();
    let mut bytes = Vec::new();
    let result = socket.read_to_end(&mut bytes).await;
    assert!(
        result.is_ok() || result.is_err_and(|error| error.kind() == io::ErrorKind::ConnectionReset)
    );
}

#[tokio::test]
async fn oversized_headers_are_bounded_and_do_not_disrupt_other_probes() {
    let server = HealthServer::bind("127.0.0.1:0".parse().unwrap(), || true)
        .await
        .unwrap();
    let mut socket = TcpStream::connect(server.local_addr()).await.unwrap();
    let request = format!(
        "GET /healthz HTTP/1.1\r\nHost: localhost\r\nX-Large: {}\r\n\r\n",
        "a".repeat(9000)
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), socket.read_to_string(&mut response))
        .await
        .unwrap();
    assert!(!response.starts_with("HTTP/1.1 200"));
    assert!(
        probe(server.local_addr(), "/healthz")
            .await
            .starts_with("HTTP/1.1 200")
    );
    server.shutdown().await.unwrap();
}
