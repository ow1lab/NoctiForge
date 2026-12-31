use std::sync::Arc;

use artifact_core::{
    ArtifactError, ArtifactPublication, ArtifactRepository, ArtifactResolver, Digest,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
    publish_artifact,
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
    let blob = Digest::new(&compressed);
    let size = u64::try_from(compressed.len())?;
    let manifest = ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: blob,
            size,
            media_type: "application/wasm+zstd".into(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    };
    let publication = ArtifactPublication::new(manifest.digest()?, manifest, compressed.into())?;
    let digest = local.publish(publication).await?;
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
    assert_eq!(local.get_manifest(&digest).await.unwrap().main.size, size);
    assert_eq!(
        publish_artifact(local.as_ref(), remote.as_ref(), digest)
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
    // Destructive cleanup requires every local repository owner to stop first.
    drop(local);
    let cleanup = LocalCleanup::new(local_path.clone());
    assert!(cleanup.clean(false).unwrap().files > 0);
    let local = Arc::new(FilesystemRepository::new(local_path).await.unwrap());
    assert!(matches!(
        local.get_manifest(&digest).await,
        Err(ArtifactError::NotFound(_))
    ));
    assert!(!local.exist_blob(&blob).await.unwrap());
    let resolver = Arc::new(ArtifactResolver::new(local.clone(), Some(remote)));
    let response = worker(resolver)
        .invoke(
            digest,
            InvokeRequest {
                payload: b"{}".to_vec(),
                context: Some(runtime_core::Context {
                    invocation_id: noctiforge_observability::new_id(),
                    ..Default::default()
                }),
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
                    context: Some(runtime_core::Context {
                        invocation_id: noctiforge_observability::new_id(),
                        ..Default::default()
                    }),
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

#[derive(Clone, Copy)]
enum PublicationReply {
    Normal,
    Lost(tonic::Code),
    WrongDigest,
    MalformedDigest,
    Reject(tonic::Code),
}

/// The lost-response cases commit through the actual server before replacing
/// its reply, so the client must not interpret a transport failure as rollback.
struct ScriptedArtifact {
    service: Artifact,
    reply: PublicationReply,
}

#[tonic::async_trait]
impl super::artifact::artifact_service_server::ArtifactService for ScriptedArtifact {
    async fn publish(
        &self,
        request: tonic::Request<super::artifact::PublishRequest>,
    ) -> Result<tonic::Response<super::artifact::PublishResponse>, tonic::Status> {
        if let PublicationReply::Reject(code) = self.reply {
            return Err(tonic::Status::new(
                code,
                "publication rejected before commit",
            ));
        }
        let response = self.service.publish(request).await?;
        match self.reply {
            PublicationReply::Normal | PublicationReply::Reject(_) => Ok(response),
            PublicationReply::Lost(code) => {
                Err(tonic::Status::new(code, "confirmation lost after commit"))
            }
            PublicationReply::WrongDigest => {
                Ok(tonic::Response::new(super::artifact::PublishResponse {
                    digest: Digest::new(b"wrong response digest").to_string(),
                }))
            }
            PublicationReply::MalformedDigest => {
                Ok(tonic::Response::new(super::artifact::PublishResponse {
                    digest: "invalid digest".into(),
                }))
            }
        }
    }

    async fn get_blob(
        &self,
        request: tonic::Request<super::artifact::GetBlobRequest>,
    ) -> Result<tonic::Response<super::artifact::GetBlobResponse>, tonic::Status> {
        self.service.get_blob(request).await
    }

    async fn get_manifest(
        &self,
        request: tonic::Request<super::artifact::GetManifestRequest>,
    ) -> Result<tonic::Response<super::artifact::GetManifestResponse>, tonic::Status> {
        self.service.get_manifest(request).await
    }
}

struct PublicationServer {
    remote: RemoteRepository,
    endpoint: String,
    shutdown: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
}

impl PublicationServer {
    async fn start(repository: Arc<dyn ArtifactRepository>, reply: PublicationReply) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
        let service = ScriptedArtifact {
            service: Artifact::new(repository),
            reply,
        };
        let task = tokio::spawn(async move {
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
        Self {
            remote: RemoteRepository::new(endpoint.clone()),
            endpoint,
            shutdown,
            task,
        }
    }

    async fn stop(self) {
        self.shutdown.send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

fn publication_fixture() -> ArtifactPublication {
    let blob = b"publication fixture";
    let manifest = ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: Digest::new(blob),
            size: u64::try_from(blob.len()).unwrap(),
            media_type: "application/wasm".into(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    };
    ArtifactPublication::new(manifest.digest().unwrap(), manifest, blob.as_slice().into()).unwrap()
}

#[tokio::test]
async fn remote_publication_is_replayable_and_concurrent() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(root.path().to_path_buf())
            .await
            .unwrap(),
    );
    let server = PublicationServer::start(repository.clone(), PublicationReply::Normal).await;
    let publication = publication_fixture();
    let digest = publication.digest();
    let (first, second) = tokio::join!(
        server.remote.publish(publication.clone()),
        server.remote.publish(publication.clone()),
    );
    assert_eq!(first.unwrap(), digest);
    assert_eq!(second.unwrap(), digest);
    assert_eq!(
        server.remote.publish(publication.clone()).await.unwrap(),
        digest
    );
    assert_eq!(
        server.remote.get_manifest(&digest).await.unwrap(),
        *publication.manifest()
    );
    assert_eq!(
        server
            .remote
            .get_blob(&publication.manifest().main.digest)
            .await
            .unwrap(),
        *publication.blob()
    );
    server.stop().await;
}

#[tokio::test]
async fn remote_publication_lost_or_invalid_confirmation_is_unknown_and_retry_confirms() {
    for reply in [
        PublicationReply::Lost(tonic::Code::Unavailable),
        PublicationReply::Lost(tonic::Code::Internal),
        PublicationReply::Lost(tonic::Code::DeadlineExceeded),
        PublicationReply::WrongDigest,
        PublicationReply::MalformedDigest,
    ] {
        let root = tempfile::tempdir().unwrap();
        let repository = Arc::new(
            FilesystemRepository::new(root.path().to_path_buf())
                .await
                .unwrap(),
        );
        let server = PublicationServer::start(repository.clone(), reply).await;
        let publication = publication_fixture();
        let digest = publication.digest();
        assert!(matches!(server.remote.publish(publication.clone()).await,
            Err(ArtifactError::PublicationOutcomeUnknown { digest: actual, .. }) if actual == digest));
        assert_eq!(
            repository.get_manifest(&digest).await.unwrap(),
            *publication.manifest()
        );
        assert_eq!(
            repository
                .get_blob(&publication.manifest().main.digest)
                .await
                .unwrap(),
            *publication.blob()
        );
        server.stop().await;
        let server = PublicationServer::start(repository, PublicationReply::Normal).await;
        assert_eq!(server.remote.publish(publication).await.unwrap(), digest);
        server.stop().await;
    }
}

#[tokio::test]
async fn remote_publication_explicit_rejections_are_definite_and_do_not_commit() {
    for code in [
        tonic::Code::InvalidArgument,
        tonic::Code::FailedPrecondition,
    ] {
        let root = tempfile::tempdir().unwrap();
        let repository = Arc::new(
            FilesystemRepository::new(root.path().to_path_buf())
                .await
                .unwrap(),
        );
        let server =
            PublicationServer::start(repository.clone(), PublicationReply::Reject(code)).await;
        let publication = publication_fixture();
        let digest = publication.digest();
        assert!(matches!(
            server.remote.publish(publication.clone()).await,
            Err(ArtifactError::Remote(_))
        ));
        assert!(matches!(
            repository.get_manifest(&digest).await,
            Err(ArtifactError::NotFound(_))
        ));
        assert!(
            !repository
                .exist_blob(&publication.manifest().main.digest)
                .await
                .unwrap()
        );
        server.stop().await;
    }
}

#[tokio::test]
async fn remote_publication_has_no_separate_write_bypass() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(root.path().to_path_buf())
            .await
            .unwrap(),
    );
    let server = PublicationServer::start(repository.clone(), PublicationReply::Normal).await;
    let publication = publication_fixture();
    assert!(matches!(
        server.remote.put_blob(publication.blob().clone()).await,
        Err(ArtifactError::UnsupportedOperation(_))
    ));
    assert!(matches!(
        server
            .remote
            .put_manifest(publication.manifest().clone())
            .await,
        Err(ArtifactError::UnsupportedOperation(_))
    ));
    let channel = tonic::transport::Endpoint::from_shared(server.endpoint.clone())
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut client = tonic::client::Grpc::new(channel);
    for path in [
        "/noctiforge.artifact.v0.ArtifactService/PutBlob",
        "/noctiforge.artifact.v0.ArtifactService/PutManifest",
    ] {
        client.ready().await.unwrap();
        let response = client
            .unary(
                tonic::Request::new(super::artifact::PublishRequest {
                    expected_digest: publication.digest().to_string(),
                    manifest: publication.manifest_content().to_vec(),
                    blob: publication.blob().to_vec(),
                }),
                tonic::codegen::http::uri::PathAndQuery::from_static(path),
                tonic_prost::ProstCodec::<
                    super::artifact::PublishRequest,
                    super::artifact::PublishResponse,
                >::default(),
            )
            .await;
        assert_eq!(
            response.err().map(|status| status.code()),
            Some(tonic::Code::Unimplemented)
        );
    }
    assert!(
        !repository
            .exist_blob(&publication.manifest().main.digest)
            .await
            .unwrap()
    );
    server.stop().await;
}
