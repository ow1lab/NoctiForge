use async_trait::async_trait;
use bytes::Bytes;

use crate::{ArtifactError, ArtifactPublication, digest::Digest, manifest::ArtifactManifest};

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
    async fn exist_blob(&self, digest: &Digest) -> Result<bool, ArtifactError>;

    /// Stores a manifest addressed by the digest of `serde_yaml::to_string` bytes.
    /// Implementations must preserve this serialization when exchanging manifests;
    /// the parsed-manifest API cannot preserve arbitrary original YAML formatting.
    /// Local caches require a verified existing main blob. Identical writes are
    /// idempotent; corrupt or conflicting existing content is rejected unchanged.
    async fn put_manifest(&self, manifest: ArtifactManifest) -> Result<Digest, ArtifactError>;
    /// Local storage verifies the stored YAML digest before parsing it.
    async fn get_manifest(&self, digest: &Digest) -> Result<ArtifactManifest, ArtifactError>;
}
