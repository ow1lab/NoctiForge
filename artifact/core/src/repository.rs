use async_trait::async_trait;
use bytes::Bytes;

use crate::{ArtifactError, digest::Digest, manifest::ArtifactManifest};

#[async_trait]
pub trait ArtifactRepository: Send + Sync {
    /// Stores a blob and returns its digest and size in bytes.
    async fn put_blob(&self, content: Bytes) -> Result<(Digest, u64), ArtifactError>;
    async fn get_blob(&self, digest: &Digest) -> Result<Bytes, ArtifactError>;
    async fn exist_blob(&self, digest: &Digest) -> Result<bool, ArtifactError>;

    /// Stores a manifest addressed by the digest of `serde_yaml::to_string` bytes.
    /// Implementations must preserve this serialization when exchanging manifests;
    /// the parsed-manifest API cannot preserve arbitrary original YAML formatting.
    async fn put_manifest(&self, manifest: ArtifactManifest) -> Result<Digest, ArtifactError>;
    async fn get_manifest(&self, digest: &Digest) -> Result<ArtifactManifest, ArtifactError>;
}
