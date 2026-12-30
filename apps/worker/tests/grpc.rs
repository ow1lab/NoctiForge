//! Exercise the standalone executable, generated client, filesystem and WASM runtime.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    process::{Child, Command, Stdio},
    time::Duration,
};

use artifact_core::{
    ArtifactRepository,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use filesystem::FilesystemRepository;
use noctiforge_protocol::{
    invocation::{InvokeRequest as Invocation, invoke_response::Result as InvocationResult},
    worker::{InvokeRequest, worker_service_client::WorkerServiceClient},
};

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn probe(address: SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

async fn known_wasm(repository: &FilesystemRepository) -> artifact_core::Digest {
    let wasm = wat::parse_str(
        r#"(module
        (memory (export "memory") 1)
        (data (i32.const 8) "\0a\02ok")
        (func (export "alloc") (param i32) (result i32) i32.const 1024)
        (func (export "dealloc") (param i32 i32))
        (func (export "run") (param i32 i32) (result i64) i64.const 34359738372))"#,
    )
    .unwrap();
    let (digest, size) = repository.put_blob(wasm.into()).await.unwrap();
    repository
        .put_manifest(ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest,
                size,
                media_type: "application/wasm".into(),
            },
            runtime: RuntimeSpec::Wasm,
            resources: None,
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn standalone_worker_invokes_known_wasm() {
    let root = tempfile::tempdir().unwrap();
    let repository = FilesystemRepository::new(root.path().into()).await.unwrap();
    let digest = known_wasm(&repository).await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let health_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let health_address = health_listener.local_addr().unwrap();
    drop(health_listener);
    // These optional dependencies accept no RPCs. Readiness and cached/direct
    // execution must not wait for them or depend on registration succeeding.
    let unavailable = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unavailable_endpoint = format!("http://{}", unavailable.local_addr().unwrap());
    let mut process = Process(
        Command::new(env!("CARGO_BIN_EXE_noctiforge-worker"))
            .args([
                "--listen",
                &address.to_string(),
                "--health-listen",
                &health_address.to_string(),
                "--remote",
                &unavailable_endpoint,
                "--scheduler-endpoint",
                &unavailable_endpoint,
                "--worker-id",
                "probe-test",
                "--advertise-endpoint",
                &format!("http://{address}"),
                "--storage-path",
            ])
            .arg(root.path())
            .env_remove("NOCTIFORGE_ARTIFACT_ENDPOINT")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut client = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            assert!(
                process.0.try_wait().unwrap().is_none(),
                "Worker exited during startup"
            );
            if let Ok(client) = WorkerServiceClient::connect(format!("http://{address}")).await {
                break client;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(probe(health_address, "/healthz").starts_with("HTTP/1.1 200"));
    assert!(probe(health_address, "/readyz").starts_with("HTTP/1.1 200"));
    assert!(probe(health_address, "/unknown").starts_with("HTTP/1.1 404"));
    for _ in 0..2 {
        let response = client
            .invoke(InvokeRequest {
                digest: digest.to_string(),
                invocation: Some(Invocation {
                    context: Some(runtime_core::Context {
                        invocation_id: noctiforge_observability::new_id(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(
            response.result,
            Some(InvocationResult::Output(b"ok".to_vec()))
        );
    }

    #[cfg(unix)]
    {
        // Verify the actual application's SIGTERM path, not only its test helper.
        assert!(
            Command::new("kill")
                .args(["-TERM", &process.0.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(status) = process.0.try_wait().unwrap() {
                    assert!(status.success());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }
}
