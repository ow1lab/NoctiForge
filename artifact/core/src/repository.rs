use async_trait::async_trait;
use bytes::Bytes;
use std::sync::Arc;

/// Opaque ownership retained until underlying preparation work actually finishes.
/// Blocking adapters must move a clone into the blocking job, not just its waiter.
pub type WorkLease = Arc<dyn Send + Sync>;

use crate::{ArtifactError, ArtifactPublication, digest::Digest, manifest::ArtifactManifest};

/// Consumer-owned maximum actual serialized lengths at repository read boundaries.
#[derive(Debug, Clone, Copy)]
pub struct ArtifactReadLimits {
    pub manifest_bytes: usize,
    pub blob_bytes: usize,
}

impl Default for ArtifactReadLimits {
    fn default() -> Self {
        Self {
            manifest_bytes: 64 * 1024,
            blob_bytes: 16 * 1024 * 1024,
        }
    }
}

#[async_trait]
pub trait ArtifactRepository: Send + Sync {
    /// Atomically makes a complete artifact available and durably commits it.
    ///
    /// Repeating the same publication must succeed without duplicate storage.
    /// An error after dispatch can have an unknown outcome; a retry confirms it.
    async fn publish(&self, publication: ArtifactPublication) -> Result<Digest, ArtifactError>;

    /// Independent local storage for cache population, not artifact publication.
    /// Remote adapters reject this operation: use `publish` instead.
    /// Stores a blob and returns its digest and size in bytes. Identical cache
    /// writes are idempotent; corrupt or conflicting existing content is rejected,
    /// never overwritten or repaired.
    async fn put_blob(&self, content: Bytes) -> Result<(Digest, u64), ArtifactError>;
    /// Local storage verifies the content digest before returning bytes.
    async fn get_blob(&self, digest: &Digest) -> Result<Bytes, ArtifactError>;

    /// Cache-write counterpart retaining preparation ownership through blocking work.
    async fn put_blob_leased(
        &self,
        content: Bytes,
        _lease: WorkLease,
    ) -> Result<(Digest, u64), ArtifactError> {
        self.put_blob(content).await
    }

    /// Bounded read retaining preparation ownership through blocking work.
    async fn get_blob_leased(
        &self,
        digest: &Digest,
        max_bytes: usize,
        _lease: WorkLease,
    ) -> Result<Bytes, ArtifactError> {
        self.get_blob_bounded(digest, max_bytes).await
    }

    /// Reads only if the actual stored length fits, before an application-owned copy.
    /// Implementations without a bounded read facility fail closed.
    async fn get_blob_bounded(
        &self,
        _digest: &Digest,
        _max_bytes: usize,
    ) -> Result<Bytes, ArtifactError> {
        Err(ArtifactError::UnsupportedOperation("bounded blob reads"))
    }
    async fn exist_blob(&self, digest: &Digest) -> Result<bool, ArtifactError>;

    /// Stores a manifest addressed by the digest of `serde_yaml::to_string` bytes.
    /// Implementations must preserve this serialization when exchanging manifests;
    /// the parsed-manifest API cannot preserve arbitrary original YAML formatting.
    /// Local caches require a verified existing main blob. Identical writes are
    /// idempotent; corrupt or conflicting existing content is rejected unchanged.
    async fn put_manifest(&self, manifest: ArtifactManifest) -> Result<Digest, ArtifactError>;
    /// Local storage verifies the stored YAML digest before parsing it.
    async fn get_manifest(&self, digest: &Digest) -> Result<ArtifactManifest, ArtifactError>;

    /// Cache-write counterpart retaining preparation ownership through blocking work.
    async fn put_manifest_leased(
        &self,
        manifest: ArtifactManifest,
        _lease: WorkLease,
    ) -> Result<Digest, ArtifactError> {
        self.put_manifest(manifest).await
    }

    /// Bounded read retaining preparation ownership through blocking work.
    async fn get_manifest_leased(
        &self,
        digest: &Digest,
        limits: ArtifactReadLimits,
        _lease: WorkLease,
    ) -> Result<ArtifactManifest, ArtifactError> {
        self.get_manifest_bounded(digest, limits).await
    }

    /// Complete read-through caching while retaining preparation ownership.
    async fn cache_manifest_leased(
        &self,
        digest: &Digest,
        manifest: ArtifactManifest,
        _lease: WorkLease,
    ) -> Result<(), ArtifactError> {
        self.cache_manifest(digest, manifest).await
    }

    /// Cache a verified manifest after its bounded blob read completes.
    ///
    /// Read-through resolvers defer manifest caching until the referenced blob is
    /// cached, keeping manifest and blob download budgets independent. Plain
    /// repositories need no additional cache operation.
    async fn cache_manifest(
        &self,
        _digest: &Digest,
        _manifest: ArtifactManifest,
    ) -> Result<(), ArtifactError> {
        Ok(())
    }

    /// Bounds manifest bytes and any blob eagerly fetched while resolving it.
    /// Implementations without a bounded read facility fail closed.
    async fn get_manifest_bounded(
        &self,
        _digest: &Digest,
        _limits: ArtifactReadLimits,
    ) -> Result<ArtifactManifest, ArtifactError> {
        Err(ArtifactError::UnsupportedOperation(
            "bounded manifest reads",
        ))
    }
}
