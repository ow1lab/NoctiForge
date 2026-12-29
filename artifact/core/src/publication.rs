use bytes::Bytes;

use crate::{ArtifactError, ArtifactRepository, Digest, manifest::ArtifactManifest};

/// A complete artifact validated for all-or-nothing publication.
///
/// Private fields prevent a caller from changing the manifest or content after
/// validation. The expected address uses the canonical manifest YAML, not the
/// formatting of an incoming document. Cloning shares the blob allocation.
#[derive(Debug, Clone)]
pub struct ArtifactPublication {
    digest: Digest,
    manifest: ArtifactManifest,
    manifest_content: Vec<u8>,
    blob: Bytes,
}

impl ArtifactPublication {
    /// Validates a complete artifact before any publication writes begin.
    ///
    /// # Errors
    /// Rejects unsupported schema versions, inconsistent sizes or digests, and
    /// manifests that cannot be serialized.
    pub fn new(
        expected: Digest,
        manifest: ArtifactManifest,
        blob: Bytes,
    ) -> Result<Self, ArtifactError> {
        manifest.validate()?;
        if manifest.schema_version != 1 {
            return Err(ArtifactError::UnsupportedSchemaVersion(
                manifest.schema_version,
            ));
        }
        verify(manifest.main.digest, Digest::new(&blob))?;
        let actual =
            u64::try_from(blob.len()).map_err(|error| ArtifactError::Storage(error.to_string()))?;
        if manifest.main.size != actual {
            return Err(ArtifactError::SizeMismatch {
                expected: manifest.main.size,
                actual,
            });
        }
        let manifest_content = serde_yaml::to_string(&manifest)?.into_bytes();
        verify(expected, Digest::new(&manifest_content))?;
        Ok(Self {
            digest: expected,
            manifest,
            manifest_content,
            blob,
        })
    }

    pub const fn digest(&self) -> Digest {
        self.digest
    }

    #[must_use]
    pub const fn manifest(&self) -> &ArtifactManifest {
        &self.manifest
    }

    #[must_use]
    pub fn manifest_content(&self) -> &[u8] {
        &self.manifest_content
    }

    #[must_use]
    pub const fn blob(&self) -> &Bytes {
        &self.blob
    }
}

fn verify(expected: Digest, actual: Digest) -> Result<(), ArtifactError> {
    if expected != actual {
        return Err(ArtifactError::DigestMismatch { expected, actual });
    }
    Ok(())
}

/// Publishes a locally stored artifact through the destination's atomic seam.
///
/// All local reads and validation complete before contacting the destination.
/// A retry uses the same address; the destination must not duplicate content.
///
/// # Errors
/// Returns source-read or validation errors before publication, or the
/// destination error. A lost remote confirmation can have an unknown outcome.
pub async fn publish_artifact(
    source: &dyn ArtifactRepository,
    destination: &dyn ArtifactRepository,
    digest: Digest,
) -> Result<Digest, ArtifactError> {
    let manifest = source.get_manifest(&digest).await?;
    let blob = source.get_blob(&manifest.main.digest).await?;
    let publication = ArtifactPublication::new(digest, manifest, blob)?;
    let actual = destination.publish(publication).await?;
    if actual != digest {
        // A destination can already have committed before returning a bad reply.
        return Err(ArtifactError::PublicationOutcomeUnknown {
            digest,
            reason: format!("destination returned unexpected digest {actual}"),
        });
    }
    Ok(digest)
}
