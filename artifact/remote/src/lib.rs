use std::time::Duration;

use artifact_core::{ArtifactError, ArtifactRepository, Digest, manifest::ArtifactManifest};
use async_trait::async_trait;
use bytes::Bytes;
use noctiforge_protocol::artifact::{
    GetBlobRequest, GetManifestRequest, PutBlobRequest, PutManifestRequest,
    artifact_service_client::ArtifactServiceClient,
};
use tonic::{
    Code, Status,
    transport::{Channel, ClientTlsConfig, Endpoint},
};

/// gRPC artifact repository. Construction never connects to the server.
pub struct RemoteRepository {
    endpoint: String,
}

impl RemoteRepository {
    #[must_use]
    pub const fn new(endpoint: String) -> Self {
        Self { endpoint }
    }

    fn endpoint(&self) -> Result<Endpoint, ArtifactError> {
        let invalid_endpoint = || {
            ArtifactError::Remote(
            "Invalid artifact endpoint: expected an absolute http:// or https:// URL, e.g. http://127.0.0.1:50051. Check --remote or NOCTIFORGE_ARTIFACT_ENDPOINT.".into(),
        )
        };
        let mut endpoint =
            Endpoint::from_shared(self.endpoint.clone()).map_err(|_| invalid_endpoint())?;
        let uri = endpoint.uri();
        if !matches!(uri.scheme_str(), Some("http" | "https"))
            || uri.host().is_none_or(str::is_empty)
        {
            return Err(invalid_endpoint());
        }
        let https = uri.scheme_str() == Some("https");
        // Log only the server authority, never URL userinfo, paths or query strings.
        tracing::debug!(
            host = uri.host(),
            port = uri.port_u16(),
            tls = https,
            "Preparing lazy artifact connection"
        );
        endpoint = endpoint
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30));
        if https {
            endpoint = endpoint
                .tls_config(ClientTlsConfig::new().with_native_roots())
                .map_err(remote_error)?;
        }
        Ok(endpoint)
    }

    fn client(&self) -> Result<ArtifactServiceClient<Channel>, ArtifactError> {
        Ok(ArtifactServiceClient::new(self.endpoint()?.connect_lazy()))
    }
}

fn remote_error(error: impl std::fmt::Display) -> ArtifactError {
    ArtifactError::Remote(error.to_string())
}

fn read_error(error: Status, digest: Digest) -> ArtifactError {
    if error.code() == Code::NotFound {
        tracing::debug!(%digest, "Artifact not found remotely");
        ArtifactError::NotFound(digest)
    } else {
        tracing::warn!(%digest, code = ?error.code(), "Remote artifact request failed");
        remote_error(error)
    }
}

fn verify(digest: Digest, content: &[u8]) -> Result<(), ArtifactError> {
    let actual = Digest::new(content);
    if digest != actual {
        tracing::warn!(expected = %digest, %actual, "Remote artifact digest verification failed");
        return Err(ArtifactError::DigestMismatch {
            expected: digest,
            actual,
        });
    }
    Ok(())
}

#[async_trait]
impl ArtifactRepository for RemoteRepository {
    async fn put_blob(&self, content: Bytes) -> Result<(Digest, u64), ArtifactError> {
        let size = u64::try_from(content.len()).map_err(remote_error)?;
        let digest = Digest::new(&content);
        tracing::debug!(%digest, size, "Uploading remote blob");
        let response = self
            .client()?
            .put_blob(PutBlobRequest {
                content: content.to_vec(),
            })
            .await
            .map_err(remote_error)?
            .into_inner();
        let actual = response.digest.parse()?;
        if actual != digest {
            return Err(ArtifactError::DigestMismatch {
                expected: digest,
                actual,
            });
        }
        tracing::info!(%digest, size, "Remote blob upload completed");
        Ok((digest, size))
    }

    async fn get_blob(&self, digest: &Digest) -> Result<Bytes, ArtifactError> {
        tracing::debug!(%digest, "Requesting remote blob");
        let response = self
            .client()?
            .get_blob(GetBlobRequest {
                digest: digest.to_string(),
            })
            .await
            .map_err(|error| read_error(error, *digest))?
            .into_inner();
        verify(*digest, &response.content)?;
        tracing::debug!(%digest, size = response.content.len(), "Remote blob download completed");
        Ok(response.content.into())
    }

    async fn exist_blob(&self, digest: &Digest) -> Result<bool, ArtifactError> {
        match self.get_blob(digest).await {
            Ok(_) => Ok(true),
            Err(ArtifactError::NotFound(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn put_manifest(&self, manifest: ArtifactManifest) -> Result<Digest, ArtifactError> {
        let content = serde_yaml::to_string(&manifest)?.into_bytes();
        let digest = Digest::new(&content);
        tracing::debug!(%digest, "Uploading remote manifest");
        let response = self
            .client()?
            .put_manifest(PutManifestRequest { content })
            .await
            .map_err(remote_error)?
            .into_inner();
        let actual = response.digest.parse()?;
        if actual != digest {
            return Err(ArtifactError::DigestMismatch {
                expected: digest,
                actual,
            });
        }
        tracing::info!(%digest, "Remote manifest upload completed");
        Ok(digest)
    }

    async fn get_manifest(&self, digest: &Digest) -> Result<ArtifactManifest, ArtifactError> {
        tracing::debug!(%digest, "Requesting remote manifest");
        let response = self
            .client()?
            .get_manifest(GetManifestRequest {
                digest: digest.to_string(),
            })
            .await
            .map_err(|error| read_error(error, *digest))?
            .into_inner();
        verify(*digest, &response.content)?;
        let manifest = serde_yaml::from_slice(&response.content)?;
        tracing::debug!(%digest, "Remote manifest download completed");
        Ok(manifest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_require_explicit_http_or_https_scheme() {
        for endpoint in [
            "127.0.0.1:50051",
            "localhost:50051",
            "",
            "ftp://localhost:50051",
        ] {
            let repository = RemoteRepository::new(endpoint.into());
            let error = repository.endpoint().unwrap_err().to_string();
            assert!(error.contains("http:// or https://"));
            assert!(error.contains("NOCTIFORGE_ARTIFACT_ENDPOINT"));
        }
        for endpoint in ["http://127.0.0.1:50051", "https://artifact.example.com"] {
            let repository = RemoteRepository::new(endpoint.into());
            assert!(repository.endpoint().is_ok());
        }
    }
}
