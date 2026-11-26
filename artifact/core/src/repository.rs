use std::str::Bytes;

use crate::{digest::Digest, error::ArtifactError, manifest::ArtifactManifest};

#[async_trait]
pub trait ArtifactRepository: Send + Sync {
    async fn put_blob(&mut self, content: Bytes) -> Result<Digest, ArtifactError>;
    async fn get_blob(&mut self, digest: Digest) -> Result<Bytes, ArtifactError>;
    async fn has_blob(&mut self, digest: Digest) -> Result<bool, ArtifactError>;

    async fn put_manifest(&mut self, manifest: ArtifactManifest) -> Result<Digest, ArtifactError>;
    async fn get_manifest(&mut self, digest: Digest) -> Result<ArtifactManifest, ArtifactError>;
}
