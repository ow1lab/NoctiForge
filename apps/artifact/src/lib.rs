use std::sync::Arc;

use artifact_core::{
    ArtifactError, ArtifactPublication, ArtifactReadLimits, ArtifactRepository, Digest,
    manifest::ArtifactManifest,
};
use tonic::{Request, Response, Status, codegen::http};

use crate::artifact::{
    GetBlobRequest, GetBlobResponse, GetManifestRequest, GetManifestResponse, PublishRequest,
    PublishResponse, artifact_service_server::ArtifactService,
};

// Tonic-generated code is not maintained here.
#[allow(
    clippy::as_conversions,
    clippy::default_trait_access,
    clippy::doc_markdown,
    clippy::missing_const_for_fn,
    clippy::too_many_lines
)]
pub mod artifact {
    tonic::include_proto!("noctiforge.artifact.v0");
}

/// Normalize tonic's pre-decode size rejection before it leaves the transport.
/// Artifact handlers never emit `OutOfRange`; inspect only the protocol category,
/// not decoder text or storage diagnostics.
pub fn transport_response<B>(mut response: http::Response<B>) -> http::Response<B> {
    if response
        .headers()
        .get("grpc-status")
        .is_some_and(|value| value == "11")
    {
        let headers = response.headers_mut();
        headers.insert("grpc-status", http::HeaderValue::from_static("8"));
        headers.insert(
            "grpc-message",
            http::HeaderValue::from_static("RESOURCE_EXHAUSTED: artifact request limit exceeded"),
        );
        headers.remove("grpc-status-details-bin");
    }
    response
}

pub struct Artifact {
    repository: Arc<dyn ArtifactRepository>,
    limits: ArtifactReadLimits,
}

impl Artifact {
    pub fn new(repository: Arc<dyn ArtifactRepository>) -> Self {
        Self {
            repository,
            limits: ArtifactReadLimits::default(),
        }
    }

    pub fn with_limits(
        repository: Arc<dyn ArtifactRepository>,
        limits: ArtifactReadLimits,
    ) -> Self {
        Self { repository, limits }
    }

    /// Unary publication includes both byte fields and their protobuf overhead.
    #[must_use]
    pub const fn transport_message_bytes(limits: ArtifactReadLimits) -> usize {
        limits
            .manifest_bytes
            .saturating_add(limits.blob_bytes)
            .saturating_add(128)
    }
}

/// Standalone artifact reads need no invocation. When supplied, correlation
/// metadata must be valid; it never becomes part of an artifact's identity.
fn invocation_id<T>(request: &Request<T>) -> Result<Option<String>, Status> {
    request
        .metadata()
        .get("x-noctiforge-invocation-id")
        .map(|value| {
            value
                .to_str()
                .ok()
                .filter(|id| noctiforge_observability::validate_id(id))
                .map(str::to_owned)
                .ok_or_else(|| Status::invalid_argument("Invalid Invocation ID metadata"))
        })
        .transpose()
}

#[tonic::async_trait]
impl ArtifactService for Artifact {
    #[tracing::instrument(level = "debug", skip_all)]
    async fn publish(
        &self,
        request: Request<PublishRequest>,
    ) -> Result<Response<PublishResponse>, Status> {
        let request = request.into_inner();
        if request.manifest.len() > self.limits.manifest_bytes {
            return Err(Status::resource_exhausted("manifest size limit exceeded"));
        }
        if request.blob.len() > self.limits.blob_bytes {
            return Err(Status::resource_exhausted(
                "stored artifact size limit exceeded",
            ));
        }
        let expected = request
            .expected_digest
            .parse()
            .map_err(|err: ArtifactError| Status::invalid_argument(err.to_string()))?;
        let manifest: ArtifactManifest = serde_yaml::from_slice(&request.manifest)
            .map_err(|err| Status::invalid_argument(format!("Invalid manifest: {err}")))?;
        let publication = ArtifactPublication::new(expected, manifest, request.blob.into())
            .map_err(|err| Status::invalid_argument(err.to_string()))?;

        tracing::debug!(%expected, "Receiving artifact publication");
        let digest = self.repository.publish(publication).await.map_err(|err| {
            // Once publication starts, storage/transport failures may follow a commit.
            // Only an explicit unsupported operation guarantees no publication occurred.
            match err {
                ArtifactError::UnsupportedOperation(_) => {
                    Status::failed_precondition(err.to_string())
                }
                _ => Status::internal(err.to_string()),
            }
        })?;

        tracing::info!(%digest, "Artifact server published artifact");
        Ok(Response::new(PublishResponse {
            digest: digest.to_string(),
        }))
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn get_blob(
        &self,
        request: Request<GetBlobRequest>,
    ) -> Result<Response<GetBlobResponse>, Status> {
        let id = invocation_id(&request)?;
        let read = async {
            let mut operation = noctiforge_observability::Operation::new("artifact.get_blob");
            let result = async {
                let request = request.into_inner();
                let digest: Digest = request
                    .digest
                    .parse()
                    .map_err(|err: ArtifactError| Status::invalid_argument(err.to_string()))?;
                tracing::debug!(%digest, "Looking up requested blob");
                let content = self
                    .repository
                    .get_blob_bounded(&digest, self.limits.blob_bytes)
                    .await
                    .map_err(|err| match err {
                        ArtifactError::NotFound(_) => Status::not_found("Artifact not found"),
                        ArtifactError::ResourceExhausted(_) => {
                            Status::resource_exhausted("stored artifact size limit exceeded")
                        }
                        _ => Status::internal("Artifact read failed"),
                    })?;

                tracing::info!(%digest, size = content.len(), "Artifact server serving blob");
                Ok(Response::new(GetBlobResponse {
                    content: content.into(),
                }))
            }
            .await;
            operation.finish(if result.is_ok() { "success" } else { "failure" });
            result
        };
        if let Some(id) = id {
            noctiforge_observability::scope(id, read).await
        } else {
            read.await
        }
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn get_manifest(
        &self,
        request: Request<GetManifestRequest>,
    ) -> Result<Response<GetManifestResponse>, Status> {
        let id = invocation_id(&request)?;
        let read = async {
            let mut operation = noctiforge_observability::Operation::new("artifact.get_manifest");
            let result = async {
                let request = request.into_inner();
                let digest: Digest = request
                    .digest
                    .parse()
                    .map_err(|err: ArtifactError| Status::invalid_argument(err.to_string()))?;

                tracing::debug!(%digest, "Looking up requested manifest");
                let manifest = self
                    .repository
                    .get_manifest_bounded(&digest, self.limits)
                    .await
                    .map_err(|err| match err {
                        ArtifactError::NotFound(_) => Status::not_found("Artifact not found"),
                        ArtifactError::ResourceExhausted(_) => {
                            Status::resource_exhausted("manifest size limit exceeded")
                        }
                        ArtifactError::InvalidResources(_) | ArtifactError::Yaml(_) => {
                            Status::invalid_argument("Invalid artifact manifest")
                        }
                        _ => Status::internal("Artifact read failed"),
                    })?;
                let content = serde_yaml::to_string(&manifest)
                    .map_err(|_| Status::internal("Artifact manifest encoding failed"))?
                    .into_bytes();

                tracing::info!(%digest, size = content.len(), "Artifact server serving manifest");
                Ok(Response::new(GetManifestResponse { content }))
            }
            .await;
            operation.finish(if result.is_ok() { "success" } else { "failure" });
            result
        };
        if let Some(id) = id {
            noctiforge_observability::scope(id, read).await
        } else {
            read.await
        }
    }
}

#[cfg(test)]
mod workflow_tests;

#[cfg(test)]
#[allow(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use artifact_core::manifest::{Descriptor, RuntimeSpec};
    use filesystem::FilesystemRepository;

    fn manifest(blob: &[u8]) -> ArtifactManifest {
        ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest: Digest::new(blob),
                size: u64::try_from(blob.len()).unwrap(),
                media_type: "application/wasm".into(),
            },
            runtime: RuntimeSpec::Wasm,
            resources: None,
        }
    }

    fn request(manifest: &ArtifactManifest, blob: &[u8]) -> PublishRequest {
        let content = serde_yaml::to_string(manifest).unwrap().into_bytes();
        PublishRequest {
            expected_digest: Digest::new(&content).to_string(),
            manifest: content,
            blob: blob.to_vec(),
        }
    }

    #[tokio::test]
    async fn malformed_correlation_is_rejected_without_storage_access() {
        let root = tempfile::tempdir().unwrap();
        let storage = root.path().join("absent");
        let service = Artifact::new(Arc::new(
            FilesystemRepository::new(storage.clone()).await.unwrap(),
        ));
        let mut request = Request::new(GetBlobRequest {
            digest: Digest::new(b"missing").to_string(),
        });
        request
            .metadata_mut()
            .insert("x-noctiforge-invocation-id", "not-a-uuid".parse().unwrap());
        assert_eq!(
            service.get_blob(request).await.unwrap_err().code(),
            tonic::Code::InvalidArgument
        );
        // Opening the repository creates its coordination file, not its database.
        assert!(!storage.join("publication").exists());
    }

    #[tokio::test]
    async fn publish_stores_blob_and_manifest_and_reads_round_trip()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let blob = b"wasm module";
        let manifest = manifest(blob);
        let request = request(&manifest, blob);
        let expected = request.expected_digest.clone();
        let service = Artifact::new(repository.clone());
        let response = service.publish(Request::new(request)).await?.into_inner();
        assert_eq!(response.digest, expected);
        assert_eq!(
            repository.get_blob(&manifest.main.digest).await?.as_ref(),
            blob
        );
        let response = service
            .get_manifest(Request::new(GetManifestRequest { digest: expected }))
            .await?
            .into_inner();
        assert_eq!(
            serde_yaml::from_slice::<ArtifactManifest>(&response.content)?,
            manifest
        );
        Ok(())
    }

    #[tokio::test]
    async fn publish_rejects_invalid_requests_without_publishing_any_blob()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let service = Artifact::new(repository.clone());
        let blob = b"wasm module";
        let mut invalid = Vec::new();
        for schema_version in [0, 2, u32::MAX] {
            let mut manifest = manifest(blob);
            manifest.schema_version = schema_version;
            invalid.push(request(&manifest, blob));
        }
        let mut invalid_resources = manifest(blob);
        invalid_resources.resources = Some(artifact_core::ArtifactResources {
            handler_fuel: Some(0),
            ..Default::default()
        });
        invalid.push(request(&invalid_resources, blob));
        let mut wrong_blob_digest = manifest(blob);
        wrong_blob_digest.main.digest = Digest::new(b"different blob");
        invalid.push(request(&wrong_blob_digest, blob));
        let mut wrong_size = manifest(blob);
        wrong_size.main.size = u64::MAX;
        invalid.push(request(&wrong_size, blob));
        let mut wrong_expected = request(&manifest(blob), blob);
        wrong_expected.expected_digest = Digest::new(b"different manifest").to_string();
        invalid.push(wrong_expected);
        for expected_digest in ["", "invalid", "abcd"] {
            let mut invalid_digest = request(&manifest(blob), blob);
            invalid_digest.expected_digest = expected_digest.into();
            invalid.push(invalid_digest);
        }
        for content in [
            Vec::new(),
            b"[invalid yaml".to_vec(),
            b"schema_version: 1".to_vec(),
        ] {
            let mut invalid_manifest = request(&manifest(blob), blob);
            invalid_manifest.manifest = content;
            invalid.push(invalid_manifest);
        }
        for request in invalid {
            let expected = request.expected_digest.parse::<Digest>().ok();
            let result = service.publish(Request::new(request)).await;
            assert_eq!(
                result.err().map(|status| status.code()),
                Some(tonic::Code::InvalidArgument)
            );
            assert!(!repository.exist_blob(&Digest::new(blob)).await?);
            assert!(
                !repository
                    .exist_blob(&wrong_blob_digest.main.digest)
                    .await?
            );
            if let Some(expected) = expected {
                assert!(matches!(
                    repository.get_manifest(&expected).await,
                    Err(ArtifactError::NotFound(_))
                ));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn publish_replay_and_concurrent_publication_are_idempotent()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let service = Artifact::new(repository.clone());
        let blob = b"wasm module";
        let manifest = manifest(blob);
        let request = request(&manifest, blob);
        let expected: Digest = request.expected_digest.parse()?;
        let (first, second) = tokio::join!(
            service.publish(Request::new(request.clone())),
            service.publish(Request::new(request.clone())),
        );
        for response in [
            first?,
            second?,
            service.publish(Request::new(request)).await?,
        ] {
            assert_eq!(response.into_inner().digest, expected.to_string());
        }
        assert_eq!(repository.get_manifest(&expected).await?, manifest);
        assert_eq!(
            repository.get_blob(&manifest.main.digest).await?.as_ref(),
            blob
        );
        Ok(())
    }

    #[tokio::test]
    async fn get_blob_parses_digest_and_reports_errors() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let blob = b"module";
        let manifest = manifest(blob);
        let request = request(&manifest, blob);
        let _ = repository
            .publish(ArtifactPublication::new(
                request.expected_digest.parse()?,
                manifest,
                blob.as_slice().into(),
            )?)
            .await?;
        let service = Artifact::new(repository);
        let response = service
            .get_blob(Request::new(GetBlobRequest {
                digest: Digest::new(blob).to_string(),
            }))
            .await?
            .into_inner();
        assert_eq!(response.content, blob);
        for (digest, expected) in [
            ("invalid".to_owned(), tonic::Code::InvalidArgument),
            (Digest::new(b"missing").to_string(), tonic::Code::NotFound),
        ] {
            let error = service
                .get_blob(Request::new(GetBlobRequest { digest }))
                .await
                .err();
            assert_eq!(error.map(|status| status.code()), Some(expected));
        }
        Ok(())
    }

    #[tokio::test]
    async fn get_manifest_parses_digest_and_reports_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let service = Artifact::new(repository);
        for (digest, expected) in [
            (String::new(), tonic::Code::InvalidArgument),
            ("invalid".to_owned(), tonic::Code::InvalidArgument),
            ("g".repeat(64), tonic::Code::InvalidArgument),
            ("abcd".to_owned(), tonic::Code::InvalidArgument),
            (Digest::new(b"missing").to_string(), tonic::Code::NotFound),
        ] {
            let error = service
                .get_manifest(Request::new(GetManifestRequest { digest }))
                .await
                .err();
            assert_eq!(error.map(|status| status.code()), Some(expected));
        }
        Ok(())
    }
}
