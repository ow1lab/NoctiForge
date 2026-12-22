use std::sync::Arc;

use artifact_core::{
    ArtifactError, ArtifactRepository, ArtifactResolver, Digest,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use artifact_remote::RemoteRepository;
use filesystem::{FilesystemRepository, LocalCleanup};
use noctiforge_protocol::invocation::invoke_response::Result as InvocationResult;
use runtime_core::{InvokeRequest, RuntimeKind};
use runtime_wasm::WasmEngine;
use worker::{pool::InstancePool, registry::RuntimeRegistry, worker::Worker};

use super::{Artifact, artifact::artifact_service_server::ArtifactServiceServer};

fn worker(repository: Arc<dyn ArtifactRepository>) -> Worker {
    let mut registry = RuntimeRegistry::default();
    registry.register(RuntimeKind::Wasm, WasmEngine::default());
    Worker::new(
        InstancePool::new(Arc::new(registry), worker::config::PoolConfig::default()),
        repository,
    )
}

async fn import_fixture(
    local: &dyn ArtifactRepository,
) -> Result<(Digest, u64, Digest), Box<dyn std::error::Error>> {
    // A real WASM module using the existing request/response ABI, compressed as
    // by the import command. Its Protobuf response contains output "ok".
    let wasm = wat::parse_str(
        r#"(module
        (memory (export "memory") 1)
        (data (i32.const 8) "\0a\02ok")
        (func (export "alloc") (param i32) (result i32) i32.const 1024)
        (func (export "dealloc") (param i32 i32))
        (func (export "run") (param i32 i32) (result i64) i64.const 34359738372)
    )"#,
    )?;
    let compressed = zstd::stream::encode_all(wasm.as_slice(), 3)?;
    let (blob, size) = local.put_blob(compressed.into()).await?;
    let manifest = ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: blob,
            size,
            media_type: "application/wasm+zstd".into(),
        },
        runtime: RuntimeSpec::Wasm,
    };
    let digest = local.put_manifest(manifest).await?;
    Ok((blob, size, digest))
}

#[tokio::test]
async fn upload_clean_download_invoke_and_invoke_offline() {
    let dir = tempfile::tempdir().unwrap();
    let local_path = dir.path().join("local");
    let local = Arc::new(FilesystemRepository::new(local_path.clone()).await.unwrap());
    let server_repository = Arc::new(
        FilesystemRepository::new(dir.path().join("server"))
            .await
            .unwrap(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
    let service = Artifact::new(server_repository);
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(ArtifactServiceServer::new(service))
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                async {
                    let _ = shutdown_rx.await;
                },
            )
            .await
    });
    let remote = Arc::new(RemoteRepository::new(endpoint));
    let (blob, size, digest) = import_fixture(local.as_ref()).await.unwrap();
    assert_eq!(
        remote
            .put_blob(local.get_blob(&blob).await.unwrap())
            .await
            .unwrap(),
        (blob, size)
    );
    assert_eq!(
        remote
            .put_manifest(local.get_manifest(&digest).await.unwrap())
            .await
            .unwrap(),
        digest
    );
    let missing = Digest::new(b"missing");
    assert!(
        matches!(remote.get_blob(&missing).await, Err(ArtifactError::NotFound(d)) if d == missing)
    );
    assert!(
        matches!(remote.get_manifest(&missing).await, Err(ArtifactError::NotFound(d)) if d == missing)
    );
    assert!(!remote.exist_blob(&missing).await.unwrap());
    assert_eq!(LocalCleanup::new(local_path).clean(false).unwrap().files, 2);
    let resolver = Arc::new(ArtifactResolver::new(local.clone(), Some(remote)));
    let response = worker(resolver)
        .invoke(
            digest,
            InvokeRequest {
                payload: b"{}".to_vec(),
                context: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        response.result,
        Some(InvocationResult::Output(b"ok".to_vec()))
    );
    assert!(local.exist_blob(&blob).await.unwrap());
    assert_eq!(
        Digest::new(
            serde_yaml::to_string(&local.get_manifest(&digest).await.unwrap())
                .unwrap()
                .as_bytes()
        ),
        digest
    );
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
    // A fresh worker and resolver rule out instance-pool reuse masking missing
    // cache entries. Even an invalid endpoint is harmless when the cache is warm.
    let unavailable: Arc<dyn ArtifactRepository> =
        Arc::new(RemoteRepository::new("not a valid endpoint".into()));
    for remote in [None, Some(unavailable)] {
        let resolver = Arc::new(ArtifactResolver::new(local.clone(), remote));
        let response = worker(resolver)
            .invoke(
                digest,
                InvokeRequest {
                    payload: b"{}".to_vec(),
                    context: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            response.result,
            Some(InvocationResult::Output(b"ok".to_vec()))
        );
    }
}
