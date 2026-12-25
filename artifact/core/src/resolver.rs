use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

use crate::{
    ArtifactError, ArtifactPublication, ArtifactReadLimits, ArtifactRepository, Digest, WorkLease,
    manifest::ArtifactManifest,
};

/// A local-first repository with optional read-through remote caching.
///
/// Constructing a resolver performs no remote operations. Remote repositories
/// should likewise connect lazily so an unavailable server cannot block local reads.
/// Manifests use the repository's canonical YAML serialization for addressing.
pub struct ArtifactResolver {
    local: Arc<dyn ArtifactRepository>,
    remote: Option<Arc<dyn ArtifactRepository>>,
}

impl ArtifactResolver {
    #[must_use]
    pub fn new(
        local: Arc<dyn ArtifactRepository>,
        remote: Option<Arc<dyn ArtifactRepository>>,
    ) -> Self {
        Self { local, remote }
    }

    fn remote(&self, digest: Digest) -> Result<&dyn ArtifactRepository, ArtifactError> {
        self.remote
            .as_deref()
            .ok_or(ArtifactError::NotFound(digest))
    }
}

fn verify(expected: Digest, actual: Digest) -> Result<(), ArtifactError> {
    if expected != actual {
        tracing::warn!(%expected, %actual, "Artifact digest verification failed");
        return Err(ArtifactError::DigestMismatch { expected, actual });
    }
    Ok(())
}

#[async_trait]
impl ArtifactRepository for ArtifactResolver {
    async fn publish(&self, publication: ArtifactPublication) -> Result<Digest, ArtifactError> {
        self.local.publish(publication).await
    }

    async fn put_blob(&self, content: Bytes) -> Result<(Digest, u64), ArtifactError> {
        self.local.put_blob(content).await
    }

    async fn get_blob(&self, digest: &Digest) -> Result<Bytes, ArtifactError> {
        match self.local.get_blob(digest).await {
            Ok(content) => {
                tracing::debug!(%digest, "Blob resolved locally");
                return Ok(content);
            }
            Err(ArtifactError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        let remote = self.remote(*digest)?;
        tracing::info!(%digest, "Blob not found locally; fetching from remote repository");
        let content = remote.get_blob(digest).await?;
        verify(*digest, Digest::new(&content))?;
        let (cached_digest, _) = self.local.put_blob(content.clone()).await?;
        verify(*digest, cached_digest)?;
        tracing::info!(%digest, size = content.len(), "Remote blob verified and cached locally");
        Ok(content)
    }

    async fn get_blob_bounded(
        &self,
        digest: &Digest,
        max_bytes: usize,
    ) -> Result<Bytes, ArtifactError> {
        self.get_blob_leased(digest, max_bytes, Arc::new(())).await
    }

    async fn get_blob_leased(
        &self,
        digest: &Digest,
        max_bytes: usize,
        lease: WorkLease,
    ) -> Result<Bytes, ArtifactError> {
        match self
            .local
            .get_blob_leased(digest, max_bytes, Arc::clone(&lease))
            .await
        {
            Ok(content) => return Ok(content),
            Err(ArtifactError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        let content = self
            .remote(*digest)?
            .get_blob_leased(digest, max_bytes, Arc::clone(&lease))
            .await?;
        verify(*digest, Digest::new(&content))?;
        let (cached_digest, _) = self.local.put_blob_leased(content.clone(), lease).await?;
        verify(*digest, cached_digest)?;
        Ok(content)
    }

    async fn get_manifest_bounded(
        &self,
        digest: &Digest,
        limits: ArtifactReadLimits,
    ) -> Result<ArtifactManifest, ArtifactError> {
        self.get_manifest_leased(digest, limits, Arc::new(())).await
    }

    async fn get_manifest_leased(
        &self,
        digest: &Digest,
        limits: ArtifactReadLimits,
        lease: WorkLease,
    ) -> Result<ArtifactManifest, ArtifactError> {
        match self
            .local
            .get_manifest_leased(digest, limits, Arc::clone(&lease))
            .await
        {
            Ok(manifest) => return Ok(manifest),
            Err(ArtifactError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        let manifest = self
            .remote(*digest)?
            .get_manifest_leased(digest, limits, lease)
            .await?;
        manifest.validate()?;
        let serialized = serde_yaml::to_string(&manifest)?;
        verify(*digest, Digest::new(serialized.as_bytes()))?;
        // Do not fetch the blob inside a manifest fetch: each logical download has
        // its own retry/time budget. Cache the manifest only after cache_manifest.
        Ok(manifest)
    }

    async fn cache_manifest(
        &self,
        digest: &Digest,
        manifest: ArtifactManifest,
    ) -> Result<(), ArtifactError> {
        self.cache_manifest_leased(digest, manifest, Arc::new(()))
            .await
    }

    async fn cache_manifest_leased(
        &self,
        digest: &Digest,
        manifest: ArtifactManifest,
        lease: WorkLease,
    ) -> Result<(), ArtifactError> {
        manifest.validate()?;
        verify(*digest, manifest.digest()?)?;
        verify(
            *digest,
            self.local.put_manifest_leased(manifest, lease).await?,
        )
    }

    async fn put_blob_leased(
        &self,
        content: Bytes,
        lease: WorkLease,
    ) -> Result<(Digest, u64), ArtifactError> {
        self.local.put_blob_leased(content, lease).await
    }

    async fn put_manifest_leased(
        &self,
        manifest: ArtifactManifest,
        lease: WorkLease,
    ) -> Result<Digest, ArtifactError> {
        self.local.put_manifest_leased(manifest, lease).await
    }

    async fn exist_blob(&self, digest: &Digest) -> Result<bool, ArtifactError> {
        if self.local.exist_blob(digest).await? {
            return Ok(true);
        }
        match &self.remote {
            Some(remote) => remote.exist_blob(digest).await,
            None => Ok(false),
        }
    }

    async fn put_manifest(&self, manifest: ArtifactManifest) -> Result<Digest, ArtifactError> {
        self.local.put_manifest(manifest).await
    }

    async fn get_manifest(&self, digest: &Digest) -> Result<ArtifactManifest, ArtifactError> {
        match self.local.get_manifest(digest).await {
            Ok(manifest) => {
                tracing::debug!(%digest, "Manifest resolved locally");
                return Ok(manifest);
            }
            Err(ArtifactError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        let remote = self.remote(*digest)?;
        tracing::info!(%digest, "Manifest not found locally; fetching from remote repository");
        let manifest = remote.get_manifest(digest).await?;
        // The trait returns a parsed manifest, not its original bytes. Verify
        // the exact serialization put_manifest will cache before writing it.
        let serialized = serde_yaml::to_string(&manifest)?;
        verify(*digest, Digest::new(serialized.as_bytes()))?;
        // Filesystem repositories require the main blob before accepting a manifest.
        self.get_blob(&manifest.main.digest).await?;
        verify(*digest, self.local.put_manifest(manifest).await?)?;
        tracing::info!(%digest, "Remote manifest verified and cached locally");
        Ok(serde_yaml::from_str(&serialized)?)
    }
}
