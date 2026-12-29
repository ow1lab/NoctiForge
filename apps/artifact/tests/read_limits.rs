use artifact::{
    Artifact,
    artifact::{
        GetBlobRequest, GetManifestRequest, PublishRequest,
        artifact_service_server::{ArtifactService, ArtifactServiceServer},
    },
};
use artifact_core::{
    ArtifactError, ArtifactPublication, ArtifactReadLimits, ArtifactRepository, Digest,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use artifact_remote::RemoteRepository;
use filesystem::FilesystemRepository;
use std::sync::Arc;
use tonic::{Code, Request};

fn manifest() -> ArtifactManifest {
    ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: Digest::new(b"wasm"),
            size: 4,
            media_type: "application/wasm".into(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    }
}

#[tokio::test]
async fn artifact_service_enforces_publication_and_read_limits_independently() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(root.path().to_path_buf())
            .await
            .unwrap(),
    );
    let manifest = manifest();
    let content = serde_yaml::to_string(&manifest).unwrap().into_bytes();
    let digest = manifest.digest().unwrap();
    let limits = ArtifactReadLimits {
        manifest_bytes: content.len(),
        blob_bytes: 4,
    };
    let service = Artifact::with_limits(repository.clone(), limits);
    service
        .publish(Request::new(PublishRequest {
            expected_digest: digest.to_string(),
            manifest: content.clone(),
            blob: b"wasm".to_vec(),
        }))
        .await
        .unwrap();
    assert_eq!(
        service
            .get_blob(Request::new(GetBlobRequest {
                digest: manifest.main.digest.to_string()
            }))
            .await
            .unwrap()
            .into_inner()
            .content,
        b"wasm"
    );
    let smaller = Artifact::with_limits(
        repository,
        ArtifactReadLimits {
            manifest_bytes: content.len().checked_sub(1).unwrap(),
            blob_bytes: 3,
        },
    );
    assert_eq!(
        smaller
            .get_blob(Request::new(GetBlobRequest {
                digest: manifest.main.digest.to_string()
            }))
            .await
            .unwrap_err()
            .code(),
        Code::ResourceExhausted
    );
    assert_eq!(
        smaller
            .get_manifest(Request::new(GetManifestRequest {
                digest: digest.to_string()
            }))
            .await
            .unwrap_err()
            .code(),
        Code::ResourceExhausted
    );
    assert_eq!(
        smaller
            .publish(Request::new(PublishRequest {
                expected_digest: digest.to_string(),
                manifest: content,
                blob: b"wasm".to_vec()
            }))
            .await
            .unwrap_err()
            .code(),
        Code::ResourceExhausted
    );
}

#[tokio::test]
async fn oversized_wire_publication_is_resource_exhausted_without_publishing() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(root.path().to_path_buf())
            .await
            .unwrap(),
    );
    let limits = ArtifactReadLimits {
        manifest_bytes: 1024,
        blob_bytes: 4,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(
        tonic::transport::Server::builder()
            .layer(tower::ServiceBuilder::new().map_response(artifact::transport_response))
            .add_service(
                ArtifactServiceServer::new(Artifact::with_limits(repository.clone(), limits))
                    .max_decoding_message_size(Artifact::transport_message_bytes(limits)),
            )
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                async {
                    let _ = shutdown_rx.await;
                },
            ),
    );
    let blob = vec![42; 4096];
    let mut manifest = manifest();
    manifest.main.digest = Digest::new(&blob);
    manifest.main.size = 4096;
    let expected = manifest.digest().unwrap();
    let mut client =
        noctiforge_protocol::artifact::artifact_service_client::ArtifactServiceClient::connect(
            format!("http://{address}"),
        )
        .await
        .unwrap()
        .max_encoding_message_size(65_536);
    let error = client
        .publish(noctiforge_protocol::artifact::PublishRequest {
            expected_digest: expected.to_string(),
            manifest: serde_yaml::to_string(&manifest).unwrap().into_bytes(),
            blob,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::ResourceExhausted);
    assert_eq!(
        error.message(),
        "RESOURCE_EXHAUSTED: artifact request limit exceeded"
    );
    assert!(matches!(
        repository.get_manifest(&expected).await,
        Err(ArtifactError::NotFound(_))
    ));
    assert!(matches!(
        repository.get_blob(&manifest.main.digest).await,
        Err(ArtifactError::NotFound(_))
    ));
    shutdown_tx.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn unary_publication_above_four_mib_uses_configured_envelope_bounds() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(root.path().to_path_buf())
            .await
            .unwrap(),
    );
    let limits = ArtifactReadLimits::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(
                ArtifactServiceServer::new(Artifact::new(repository.clone()))
                    .max_decoding_message_size(Artifact::transport_message_bytes(limits))
                    .max_encoding_message_size(Artifact::transport_message_bytes(limits)),
            )
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                async {
                    let _ = shutdown_rx.await;
                },
            ),
    );
    let blob = vec![42; 4_194_305];
    let manifest = ArtifactManifest {
        schema_version: 1,
        main: Descriptor {
            digest: Digest::new(&blob),
            size: 4_194_305,
            media_type: "application/wasm".into(),
        },
        runtime: RuntimeSpec::Wasm,
        resources: None,
    };
    let expected = manifest.digest().unwrap();
    let publication = ArtifactPublication::new(expected, manifest.clone(), blob.into()).unwrap();
    let remote = RemoteRepository::new(format!("http://{address}"));
    assert_eq!(remote.publish(publication).await.unwrap(), expected);
    assert_eq!(
        remote
            .get_blob_bounded(&manifest.main.digest, 4_194_305)
            .await
            .unwrap()
            .len(),
        4_194_305
    );
    assert_eq!(repository.get_manifest(&expected).await.unwrap(), manifest);
    shutdown_tx.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn remote_bounded_reads_accept_envelope_overhead_and_reject_excess() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(
        FilesystemRepository::new(root.path().to_path_buf())
            .await
            .unwrap(),
    );
    let manifest = manifest();
    let _ = repository
        .put_blob(b"wasm".as_slice().into())
        .await
        .unwrap();
    let digest = repository.put_manifest(manifest.clone()).await.unwrap();
    let length = serde_yaml::to_string(&manifest).unwrap().len();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(ArtifactServiceServer::new(Artifact::new(repository)))
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                async {
                    let _ = shutdown_rx.await;
                },
            ),
    );
    let remote = RemoteRepository::new(format!("http://{address}"));
    assert_eq!(
        remote
            .get_blob_bounded(&manifest.main.digest, 4)
            .await
            .unwrap()
            .as_ref(),
        b"wasm"
    );
    assert_eq!(
        remote
            .get_manifest_bounded(
                &digest,
                ArtifactReadLimits {
                    manifest_bytes: length,
                    blob_bytes: 4
                }
            )
            .await
            .unwrap(),
        manifest
    );
    assert!(matches!(
        remote.get_blob_bounded(&manifest.main.digest, 3).await,
        Err(ArtifactError::ResourceExhausted(_))
    ));
    assert!(matches!(
        remote
            .get_manifest_bounded(
                &digest,
                ArtifactReadLimits {
                    manifest_bytes: length.checked_sub(1).unwrap(),
                    blob_bytes: 4
                }
            )
            .await,
        Err(ArtifactError::ResourceExhausted(_))
    ));
    assert!(matches!(
        remote
            .get_manifest_bounded(
                &digest,
                ArtifactReadLimits {
                    manifest_bytes: 1,
                    blob_bytes: 4
                }
            )
            .await,
        Err(ArtifactError::ResourceExhausted(_))
    ));
    shutdown_tx.send(()).unwrap();
    task.await.unwrap().unwrap();
}
