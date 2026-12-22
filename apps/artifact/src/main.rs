use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use artifact_core::{ArtifactError, ArtifactRepository, Digest, manifest::ArtifactManifest};
use clap::Parser;
use filesystem::FilesystemRepository;
use tonic::{Request, Response, Status};

use crate::artifact::{
    GetBlobRequest, GetBlobResponse, GetManifestRequest, GetManifestResponse, PutBlobRequest,
    PutBlobResponse, PutManifestRequest, PutManifestResponse,
    artifact_service_server::{ArtifactService, ArtifactServiceServer},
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

pub struct Artifact {
    repository: Arc<dyn ArtifactRepository>,
}

impl Artifact {
    pub fn new(repository: Arc<dyn ArtifactRepository>) -> Self {
        Self { repository }
    }
}

#[tonic::async_trait]
impl ArtifactService for Artifact {
    #[tracing::instrument(level = "debug", skip_all)]
    async fn put_blob(
        &self,
        request: Request<PutBlobRequest>,
    ) -> Result<Response<PutBlobResponse>, Status> {
        let request = request.into_inner();

        tracing::debug!(size = request.content.len(), "Receiving blob upload");
        let (digest, size) = self
            .repository
            .put_blob(request.content.into())
            .await
            .map_err(|err| Status::internal(err.to_string()))?;

        tracing::info!(%digest, size, "Artifact server stored blob");
        Ok(Response::new(PutBlobResponse {
            digest: digest.to_string(),
        }))
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn get_blob(
        &self,
        request: Request<GetBlobRequest>,
    ) -> Result<Response<GetBlobResponse>, Status> {
        let request = request.into_inner();

        let digest: Digest = request
            .digest
            .parse()
            .map_err(|err: ArtifactError| Status::invalid_argument(err.to_string()))?;
        tracing::debug!(%digest, "Looking up requested blob");
        let content = self
            .repository
            .get_blob(&digest)
            .await
            .map_err(|err| match err {
                ArtifactError::NotFound(_) => Status::not_found(err.to_string()),
                _ => Status::internal(err.to_string()),
            })?;

        tracing::info!(%digest, size = content.len(), "Artifact server serving blob");
        Ok(Response::new(GetBlobResponse {
            content: content.into(),
        }))
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn put_manifest(
        &self,
        request: Request<PutManifestRequest>,
    ) -> Result<Response<PutManifestResponse>, Status> {
        let request = request.into_inner();

        tracing::debug!(size = request.content.len(), "Receiving manifest upload");
        let manifest: ArtifactManifest = serde_yaml::from_slice(&request.content)
            .map_err(|err| Status::invalid_argument(format!("Invalid manifest: {err}")))?;

        let digest = self
            .repository
            .put_manifest(manifest)
            .await
            .map_err(|err| match err {
                ArtifactError::NotFound(_) => Status::not_found(err.to_string()),
                _ => Status::internal(err.to_string()),
            })?;

        tracing::info!(%digest, "Artifact server stored manifest");
        Ok(Response::new(PutManifestResponse {
            digest: digest.to_string(),
        }))
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn get_manifest(
        &self,
        request: Request<GetManifestRequest>,
    ) -> Result<Response<GetManifestResponse>, Status> {
        let request = request.into_inner();
        let digest: Digest = request
            .digest
            .parse()
            .map_err(|err: ArtifactError| Status::invalid_argument(err.to_string()))?;

        tracing::debug!(%digest, "Looking up requested manifest");
        let manifest = self
            .repository
            .get_manifest(&digest)
            .await
            .map_err(|err| match err {
                ArtifactError::NotFound(_) => Status::not_found(err.to_string()),
                _ => Status::internal(err.to_string()),
            })?;
        let content = serde_yaml::to_string(&manifest)
            .map_err(|err| Status::internal(err.to_string()))?
            .into_bytes();

        tracing::info!(%digest, size = content.len(), "Artifact server serving manifest");
        Ok(Response::new(GetManifestResponse { content }))
    }
}

#[derive(Parser)]
#[command(version, about = "Filesystem-backed artifact gRPC server")]
struct Cli {
    /// Address on which to serve gRPC requests.
    #[arg(long, default_value = "127.0.0.1:50051")]
    listen: SocketAddr,

    /// Directory in which to store blobs and manifests.
    #[arg(long, default_value = "/var/lib/noctiforge/artifact")]
    storage_path: PathBuf,
}

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::builder()
                .with_default_directive(tracing::level_filters::LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .with_writer(std::io::stderr)
        .try_init()
        .map_err(|err| color_eyre::eyre::eyre!("Failed to initialize logging: {err}"))?;

    let repository = FilesystemRepository::new(cli.storage_path.clone()).await?;
    tracing::info!(storage_path = %cli.storage_path.display(), "Repository initialized");
    let service = Artifact::new(Arc::new(repository));

    let listener = tokio::net::TcpListener::bind(cli.listen).await?;
    tracing::info!(address = %listener.local_addr()?, "Artifact server listening");

    tonic::transport::Server::builder()
        .add_service(ArtifactServiceServer::new(service))
        .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
        .await?;

    tracing::info!("Artifact server stopped");
    Ok(())
}

#[cfg(test)]
mod workflow_tests;

#[cfg(test)]
// Assertions should fail the test, while `?` propagates setup errors.
#[allow(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use artifact_core::manifest::{Descriptor, RuntimeSpec};
    use filesystem::FilesystemRepository;

    #[tokio::test]
    async fn get_blob_parses_digest_and_reports_errors() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let (digest, _) = repository.put_blob(b"module".as_slice().into()).await?;
        let service = Artifact::new(repository);
        let response = service
            .get_blob(Request::new(GetBlobRequest {
                digest: digest.to_string(),
            }))
            .await?
            .into_inner();
        assert_eq!(response.content, b"module");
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
    async fn put_manifest_stores_manifest() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let (digest, size) = repository
            .put_blob(b"wasm module".as_slice().into())
            .await?;
        let manifest = ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest,
                size,
                media_type: "application/wasm".into(),
            },
            runtime: RuntimeSpec::Wasm,
        };
        let content = serde_yaml::to_string(&manifest)?.into_bytes();
        let service = Artifact::new(repository.clone());

        let response = service
            .put_manifest(Request::new(PutManifestRequest { content }))
            .await?
            .into_inner();

        let expected_digest = repository.put_manifest(manifest).await?;
        assert_eq!(response.digest, expected_digest.to_string());
        let stored = repository.get_manifest(&expected_digest).await?;
        assert_eq!(stored.main.digest, digest);
        assert_eq!(stored.main.size, size);
        Ok(())
    }

    #[tokio::test]
    async fn get_manifest_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let (digest, size) = repository
            .put_blob(b"wasm module".as_slice().into())
            .await?;
        let manifest = ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest,
                size,
                media_type: "application/wasm".into(),
            },
            runtime: RuntimeSpec::Wasm,
        };
        let service = Artifact::new(repository);
        let response = service
            .put_manifest(Request::new(PutManifestRequest {
                content: serde_yaml::to_string(&manifest)?.into_bytes(),
            }))
            .await?
            .into_inner();

        let response = service
            .get_manifest(Request::new(GetManifestRequest {
                digest: response.digest,
            }))
            .await?
            .into_inner();

        assert_eq!(
            serde_yaml::from_slice::<ArtifactManifest>(&response.content)?,
            manifest
        );
        Ok(())
    }

    #[tokio::test]
    async fn get_manifest_rejects_invalid_digest() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let service = Artifact::new(repository);

        for digest in ["", "invalid", &"g".repeat(64), "abcd"] {
            let result = service
                .get_manifest(Request::new(GetManifestRequest {
                    digest: digest.into(),
                }))
                .await;
            assert_eq!(
                result.err().map(|status| status.code()),
                Some(tonic::Code::InvalidArgument)
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn get_manifest_reports_missing_manifest() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let service = Artifact::new(repository);

        let result = service
            .get_manifest(Request::new(GetManifestRequest {
                digest: Digest::new(b"missing").to_string(),
            }))
            .await;

        assert_eq!(
            result.err().map(|status| status.code()),
            Some(tonic::Code::NotFound)
        );
        Ok(())
    }

    #[tokio::test]
    async fn put_manifest_rejects_invalid_content() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let service = Artifact::new(repository);

        for content in [
            Vec::new(),
            b"[invalid yaml".to_vec(),
            b"schema_version: 1".to_vec(),
        ] {
            let result = service
                .put_manifest(Request::new(PutManifestRequest { content }))
                .await;
            assert_eq!(
                result.err().map(|status| status.code()),
                Some(tonic::Code::InvalidArgument)
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn put_manifest_reports_missing_blob() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = Arc::new(FilesystemRepository::new(root.path().to_path_buf()).await?);
        let service = Artifact::new(repository);
        let manifest = ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest: Digest::new(b"missing"),
                size: 7,
                media_type: "application/wasm".into(),
            },
            runtime: RuntimeSpec::Wasm,
        };

        let result = service
            .put_manifest(Request::new(PutManifestRequest {
                content: serde_yaml::to_string(&manifest)?.into_bytes(),
            }))
            .await;

        assert_eq!(
            result.err().map(|status| status.code()),
            Some(tonic::Code::NotFound)
        );
        Ok(())
    }
}
