mod cleanup;
mod coordination;
mod publication;

pub use cleanup::{CleanupReport, LocalCleanup};

use bytes::Bytes;
use std::path::PathBuf;

use artifact_core::{
    ArtifactError, ArtifactPublication, ArtifactReadLimits, ArtifactRepository, Digest, WorkLease,
    manifest::ArtifactManifest,
};
use publication::PublicationStore;

use async_trait::async_trait;

pub(crate) const PUBLICATION_PATH: &str = "publication";
const BLOB_PATH: &str = "blob";
const MANIFEST_PATH: &str = "manifest";

/// Stores digest-addressed artifacts on disk.
///
/// Publications and independent cache writes use `publication/artifacts.sqlite3`.
/// Legacy loose files are ignored and left untouched until explicit cleanup.
/// An open handle prevents destructive cleanup of the same local repository.
/// Coordination is advisory: keep the root and its coordination file stable,
/// and do not bypass the repository API with raw filesystem/SQLite clients.
pub struct FilesystemRepository {
    publications: PublicationStore,
}

#[async_trait]
impl ArtifactRepository for FilesystemRepository {
    async fn publish(&self, publication: ArtifactPublication) -> Result<Digest, ArtifactError> {
        self.publications.publish(publication).await
    }

    async fn put_blob(&self, content: Bytes) -> Result<(Digest, u64), ArtifactError> {
        self.publications.put_blob(content).await
    }

    async fn get_blob(&self, digest: &Digest) -> Result<Bytes, ArtifactError> {
        self.publications
            .blob(*digest)
            .await?
            .ok_or(ArtifactError::NotFound(*digest))
    }

    async fn get_blob_bounded(
        &self,
        digest: &Digest,
        max_bytes: usize,
    ) -> Result<Bytes, ArtifactError> {
        self.publications
            .blob_bounded(*digest, max_bytes)
            .await?
            .ok_or(ArtifactError::NotFound(*digest))
    }

    async fn get_manifest_bounded(
        &self,
        digest: &Digest,
        limits: ArtifactReadLimits,
    ) -> Result<ArtifactManifest, ArtifactError> {
        let content = self
            .publications
            .manifest_bounded(*digest, limits.manifest_bytes)
            .await?
            .ok_or(ArtifactError::NotFound(*digest))?;
        Ok(serde_yaml::from_slice(&content)?)
    }

    async fn get_blob_leased(
        &self,
        digest: &Digest,
        max_bytes: usize,
        lease: WorkLease,
    ) -> Result<Bytes, ArtifactError> {
        self.publications
            .blob_leased(*digest, max_bytes, Some(lease))
            .await?
            .ok_or(ArtifactError::NotFound(*digest))
    }

    async fn get_manifest_leased(
        &self,
        digest: &Digest,
        limits: ArtifactReadLimits,
        lease: WorkLease,
    ) -> Result<ArtifactManifest, ArtifactError> {
        let content = self
            .publications
            .manifest_leased(*digest, limits.manifest_bytes, Some(lease))
            .await?
            .ok_or(ArtifactError::NotFound(*digest))?;
        Ok(serde_yaml::from_slice(&content)?)
    }

    async fn put_blob_leased(
        &self,
        content: Bytes,
        lease: WorkLease,
    ) -> Result<(Digest, u64), ArtifactError> {
        self.publications
            .put_blob_leased(content, Some(lease))
            .await
    }

    async fn put_manifest_leased(
        &self,
        manifest: ArtifactManifest,
        lease: WorkLease,
    ) -> Result<Digest, ArtifactError> {
        self.publications
            .put_manifest_leased(manifest, Some(lease))
            .await
    }

    async fn exist_blob(&self, digest: &Digest) -> Result<bool, ArtifactError> {
        Ok(self.publications.blob(*digest).await?.is_some())
    }

    async fn put_manifest(&self, manifest: ArtifactManifest) -> Result<Digest, ArtifactError> {
        self.publications.put_manifest(manifest).await
    }

    async fn get_manifest(&self, digest: &Digest) -> Result<ArtifactManifest, ArtifactError> {
        let content = self
            .publications
            .manifest(*digest)
            .await?
            .ok_or(ArtifactError::NotFound(*digest))?;
        Ok(serde_yaml::from_slice(&content)?)
    }
}

impl FilesystemRepository {
    /// Create/open durable storage before advertising server readiness.
    ///
    /// Unlike `new`, this eagerly initializes the database without publishing
    /// any artifact or adding cache entries.
    ///
    /// # Errors
    /// Returns storage or filesystem errors if initialization fails.
    pub async fn initialize(&self) -> Result<(), ArtifactError> {
        self.publications.initialize().await
    }

    /// Opens a repository, recovering interrupted SQLite writes.
    ///
    /// Creates the root and its persistent coordination file if absent; the
    /// database is created lazily on the first write. Legacy files are ignored.
    /// Fails promptly if destructive cleanup is using the selected root.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactError::Io`] for filesystem errors, or
    /// [`ArtifactError::Storage`] if the database cannot be opened or recovered.
    pub async fn new(root: PathBuf) -> Result<Self, ArtifactError> {
        let publications = PublicationStore::open(root.clone()).await?;
        tracing::debug!(path = %root.display(), "Opened filesystem artifact repository");
        Ok(Self { publications })
    }
}

#[cfg(test)]
mod initialization_tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[tokio::test]
    async fn initialize_opens_storage_without_publishing_artifacts() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repository");
        let repository = FilesystemRepository::new(root.clone()).await.unwrap();
        assert!(root.is_dir());
        assert!(root.join(".repository.lock").is_file());
        assert!(!root.join(PUBLICATION_PATH).exists());
        repository.initialize().await.unwrap();
        repository.initialize().await.unwrap();
        let connection =
            rusqlite::Connection::open(root.join(PUBLICATION_PATH).join("artifacts.sqlite3"))
                .unwrap();
        let blobs: i64 = connection
            .query_row("SELECT count(*) FROM blobs", [], |row| row.get(0))
            .unwrap();
        let manifests: i64 = connection
            .query_row("SELECT count(*) FROM manifests", [], |row| row.get(0))
            .unwrap();
        assert_eq!((blobs, manifests), (0, 0));
    }

    #[tokio::test]
    async fn initialize_rejects_an_unusable_storage_path() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("not-a-directory");
        std::fs::write(&root, b"occupied").unwrap();
        let result = FilesystemRepository::new(root).await;
        if let Ok(repository) = result {
            assert!(repository.initialize().await.is_err());
        }
    }
}
