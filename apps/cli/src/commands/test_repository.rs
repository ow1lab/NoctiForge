use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use artifact_core::{
    ArtifactError, ArtifactPublication, ArtifactRepository, Digest, manifest::ArtifactManifest,
};
use async_trait::async_trait;
use bytes::Bytes;

#[derive(Default)]
pub(super) struct RecordingRepository {
    artifact: Option<ArtifactPublication>,
    pub publications: Mutex<Vec<ArtifactPublication>>,
    legacy_writes: AtomicUsize,
    unknown_outcome: bool,
}

impl RecordingRepository {
    pub fn with_artifact(artifact: ArtifactPublication) -> Self {
        Self {
            artifact: Some(artifact),
            ..Self::default()
        }
    }

    pub fn with_unknown_outcome() -> Self {
        Self {
            unknown_outcome: true,
            ..Self::default()
        }
    }

    pub fn legacy_writes(&self) -> usize {
        self.legacy_writes.load(Ordering::SeqCst)
    }

    fn reject_legacy_write(&self) -> ArtifactError {
        self.legacy_writes.fetch_add(1, Ordering::SeqCst);
        ArtifactError::Remote("CLI must use atomic publication, not legacy writes".into())
    }
}

#[async_trait]
impl ArtifactRepository for RecordingRepository {
    async fn publish(&self, publication: ArtifactPublication) -> Result<Digest, ArtifactError> {
        let digest = publication.digest();
        self.publications.lock().unwrap().push(publication);
        if self.unknown_outcome {
            return Err(ArtifactError::PublicationOutcomeUnknown {
                digest,
                reason: "response lost after publication was sent".into(),
            });
        }
        Ok(digest)
    }

    async fn put_blob(&self, _content: Bytes) -> Result<(Digest, u64), ArtifactError> {
        Err(self.reject_legacy_write())
    }

    async fn put_manifest(&self, _manifest: ArtifactManifest) -> Result<Digest, ArtifactError> {
        Err(self.reject_legacy_write())
    }

    async fn get_blob(&self, digest: &Digest) -> Result<Bytes, ArtifactError> {
        self.artifact
            .as_ref()
            .filter(|artifact| artifact.manifest().main.digest == *digest)
            .map(|artifact| artifact.blob().clone())
            .ok_or(ArtifactError::NotFound(*digest))
    }

    async fn get_manifest(&self, digest: &Digest) -> Result<ArtifactManifest, ArtifactError> {
        self.artifact
            .as_ref()
            .filter(|artifact| artifact.digest() == *digest)
            .map(|artifact| artifact.manifest().clone())
            .ok_or(ArtifactError::NotFound(*digest))
    }

    async fn exist_blob(&self, digest: &Digest) -> Result<bool, ArtifactError> {
        Ok(self
            .artifact
            .as_ref()
            .is_some_and(|artifact| artifact.manifest().main.digest == *digest))
    }
}
