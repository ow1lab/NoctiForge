mod cleanup;
mod publication;

pub use cleanup::{CleanupReport, LocalCleanup};

use bytes::Bytes;
use std::path::PathBuf;
use tokio::fs;

use artifact_core::{
    ArtifactError, ArtifactPublication, ArtifactRepository, Digest, manifest::ArtifactManifest,
};
use publication::PublicationStore;

use async_trait::async_trait;

pub(crate) const PUBLICATION_PATH: &str = "publication";
const BLOB_PATH: &str = "blob";
const MANIFEST_PATH: &str = "manifest";

/// Stores digest-addressed artifacts on disk.
///
/// Publications are committed atomically in `publication/artifacts.sqlite3`.
/// Independent cache writes use legacy `blob/` and `manifest/` trees, with the
/// first two hex digits of the digest used as a subdirectory. Reads prefer
/// published contents and fall back to those legacy trees.
pub struct FilesystemRepository {
    root: PathBuf,
    publications: PublicationStore,
}

#[async_trait]
impl ArtifactRepository for FilesystemRepository {
    async fn publish(&self, publication: ArtifactPublication) -> Result<Digest, ArtifactError> {
        self.publications.publish(publication).await
    }

    async fn put_blob(&self, content: Bytes) -> Result<(Digest, u64), ArtifactError> {
        let size = u64::try_from(content.len())
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
        let digest = Digest::new(&content);
        let file_path = self.blob_filepath(&digest);

        if file_path.exists() {
            tracing::debug!(%digest, size, "Blob already stored locally");
            return Ok((digest, size));
        }

        if let Some(directory) = file_path.parent() {
            fs::create_dir_all(directory).await?;
        }

        fs::write(&file_path, &content).await?;
        tracing::debug!(%digest, size, "Stored local blob");

        Ok((digest, size))
    }

    async fn get_blob(&self, digest: &Digest) -> Result<Bytes, ArtifactError> {
        if let Some(content) = self.publications.blob(*digest).await? {
            return Ok(content);
        }
        let (prefix, suffix) = split_digest(digest);
        let file_path = self.blob_path().join(prefix).join(suffix);

        let content = fs::read(file_path).await.map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => ArtifactError::NotFound(*digest),
            _ => ArtifactError::Io(err),
        })?;

        tracing::debug!(%digest, size = content.len(), "Read local blob");
        Ok(Bytes::from(content))
    }

    async fn exist_blob(&self, digest: &Digest) -> Result<bool, ArtifactError> {
        if self.publications.contains_blob(*digest).await? {
            return Ok(true);
        }
        let (prefix, suffix) = split_digest(digest);
        let file_path = self.blob_path().join(prefix).join(suffix);
        Ok(file_path.exists())
    }

    /// Serializes `manifest` as YAML and stores it under the digest of those YAML bytes.
    /// Storing the same manifest again returns the same digest.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactError::Yaml`] if serialization fails, or
    /// [`ArtifactError::Io`] if the manifest directory cannot be created or
    /// the file cannot be written.
    async fn put_manifest(&self, manifest: ArtifactManifest) -> Result<Digest, ArtifactError> {
        // TODO: Validate also the size and other things
        if !self.exist_blob(&manifest.main.digest).await? {
            return Err(ArtifactError::NotFound(manifest.main.digest));
        }

        let content = serde_yaml::to_string(&manifest)?;
        let digest = Digest::new(content.as_bytes());
        let file_path = self.manifest_filepath(&digest);

        if file_path.exists() {
            tracing::debug!(%digest, "Manifest already stored locally");
            return Ok(digest);
        }

        if let Some(directory) = file_path.parent() {
            fs::create_dir_all(directory).await?;
        }

        fs::write(&file_path, &content).await?;
        tracing::debug!(%digest, blob_digest = %manifest.main.digest, "Stored local manifest");

        Ok(digest)
    }

    async fn get_manifest(&self, digest: &Digest) -> Result<ArtifactManifest, ArtifactError> {
        if let Some(content) = self.publications.manifest(*digest).await? {
            return Ok(serde_yaml::from_slice(&content)?);
        }
        let (prefix, suffix) = split_digest(digest);
        let file_path = self.manifest_path().join(prefix).join(suffix);

        let content = fs::read(file_path).await.map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => ArtifactError::NotFound(*digest),
            _ => ArtifactError::Io(err),
        })?;

        let manifest = serde_yaml::from_slice::<ArtifactManifest>(&content)?;
        tracing::debug!(%digest, "Read local manifest");
        Ok(manifest)
    }
}

impl FilesystemRepository {
    /// Opens a repository, recovering interrupted SQLite publications.
    ///
    /// Creates the blob directory if necessary. The publication database is
    /// created lazily on the first publication; an existing one is recovered.
    /// The manifest directory is created on its first independent cache write.
    /// Existing legacy repository contents are left intact.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactError::Io`] if directories cannot be created or synced,
    /// or [`ArtifactError::Storage`] if the database cannot be opened or recovered.
    pub async fn new(root: PathBuf) -> Result<Self, ArtifactError> {
        fs::create_dir_all(root.join(BLOB_PATH)).await?;
        let publications = PublicationStore::open(root.clone()).await?;
        tracing::debug!(path = %root.display(), "Opened filesystem artifact repository");
        Ok(Self { root, publications })
    }

    fn blob_filepath(&self, digest: &Digest) -> PathBuf {
        let (prefix, suffix) = split_digest(digest);
        self.blob_path().join(prefix).join(suffix)
    }

    fn blob_path(&self) -> PathBuf {
        self.root.join(BLOB_PATH)
    }

    fn manifest_filepath(&self, digest: &Digest) -> PathBuf {
        let (prefix, suffix) = split_digest(digest);
        self.manifest_path().join(prefix).join(suffix)
    }

    fn manifest_path(&self) -> PathBuf {
        self.root.join(MANIFEST_PATH)
    }
}

fn split_digest(digest: &Digest) -> (String, String) {
    let hex = digest.to_string();
    let (prefix, suffix) = hex.split_at(2);

    (prefix.to_owned(), suffix.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use artifact_core::manifest::{Descriptor, RuntimeSpec};

    fn manifest_for(digest: Digest, size: u64) -> ArtifactManifest {
        ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest,
                size,
                media_type: "application/wasm".to_owned(),
            },
            runtime: RuntimeSpec::Wasm,
        }
    }

    #[tokio::test]
    async fn blob_round_trip_and_layout() {
        let dir = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let content = Bytes::from_static(b"hello, filesystem repository");

        let (digest, size) = repository.put_blob(content.clone()).await.unwrap();
        assert_eq!(digest, Digest::new(&content));
        assert_eq!(u64::try_from(content.len()), Ok(size));
        assert_eq!(
            fs::read(repository.blob_filepath(&digest)).await.unwrap(),
            content
        );
        assert_eq!(repository.get_blob(&digest).await.unwrap(), content);

        // The data must remain readable after constructing a new repository instance.
        let reopened = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        assert_eq!(reopened.get_blob(&digest).await.unwrap(), content);
        assert_eq!(
            reopened.put_blob(content.clone()).await.unwrap(),
            (digest, size)
        );
        assert_eq!(reopened.get_blob(&digest).await.unwrap(), content);
    }

    #[tokio::test]
    async fn empty_blob_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let (digest, size) = repository.put_blob(Bytes::new()).await.unwrap();

        assert_eq!(size, 0);
        assert_eq!(digest, Digest::new(b""));
        assert!(repository.get_blob(&digest).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn manifest_round_trip_and_layout() {
        let dir = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let blob = Bytes::from_static(b"wasm module");
        let (blob_digest, size) = repository.put_blob(blob).await.unwrap();
        let manifest = manifest_for(blob_digest, size);
        let serialized = serde_yaml::to_string(&manifest).unwrap();

        let digest = repository.put_manifest(manifest).await.unwrap();
        assert_eq!(digest, Digest::new(serialized.as_bytes()));
        assert_eq!(
            fs::read(repository.manifest_filepath(&digest))
                .await
                .unwrap(),
            serialized.as_bytes()
        );
        let reopened = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let loaded = reopened.get_manifest(&digest).await.unwrap();
        assert_eq!(serde_yaml::to_string(&loaded).unwrap(), serialized);
        assert_eq!(reopened.put_manifest(loaded).await.unwrap(), digest);
    }

    #[tokio::test]
    async fn exist_blob_reflects_stored_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let content = Bytes::from_static(b"blob existence");
        let digest = Digest::new(&content);

        assert!(!repository.exist_blob(&digest).await.unwrap());
        let (stored_digest, size) = repository.put_blob(content.clone()).await.unwrap();
        assert_eq!(stored_digest, digest);
        assert_eq!(u64::try_from(content.len()), Ok(size));
        assert!(repository.exist_blob(&digest).await.unwrap());
        fs::remove_file(repository.blob_filepath(&digest))
            .await
            .unwrap();
        assert!(!repository.exist_blob(&digest).await.unwrap());
    }

    #[tokio::test]
    async fn putting_existing_blob_does_not_overwrite_it() {
        let dir = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let content = Bytes::from_static(b"original blob");
        let (digest, size) = repository.put_blob(content.clone()).await.unwrap();
        fs::write(repository.blob_filepath(&digest), b"replacement")
            .await
            .unwrap();

        assert_eq!(repository.put_blob(content).await.unwrap(), (digest, size));
        assert_eq!(
            repository.get_blob(&digest).await.unwrap(),
            b"replacement"[..]
        );
    }

    #[tokio::test]
    async fn manifest_requires_its_main_blob() {
        let dir = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let missing = Digest::new(b"missing main blob");
        let manifest = manifest_for(missing, 17);
        let digest = Digest::new(serde_yaml::to_string(&manifest).unwrap().as_bytes());

        assert!(matches!(
            repository.put_manifest(manifest).await,
            Err(ArtifactError::NotFound(d)) if d == missing
        ));
        assert!(!repository.manifest_filepath(&digest).exists());
    }

    #[tokio::test]
    async fn putting_existing_manifest_does_not_overwrite_it() {
        let dir = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let (blob_digest, size) = repository
            .put_blob(Bytes::from_static(b"module"))
            .await
            .unwrap();
        let manifest = manifest_for(blob_digest, size);
        let digest = repository
            .put_manifest(manifest_for(blob_digest, size))
            .await
            .unwrap();
        fs::write(repository.manifest_filepath(&digest), b"replacement")
            .await
            .unwrap();

        assert_eq!(repository.put_manifest(manifest).await.unwrap(), digest);
        assert_eq!(
            fs::read(repository.manifest_filepath(&digest))
                .await
                .unwrap(),
            b"replacement"
        );
    }

    #[tokio::test]
    async fn missing_entries_return_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let digest = Digest::new(b"not stored");

        assert!(matches!(
            repository.get_blob(&digest).await,
            Err(ArtifactError::NotFound(missing)) if missing == digest
        ));
        assert!(matches!(
            repository.get_manifest(&digest).await,
            Err(ArtifactError::NotFound(missing)) if missing == digest
        ));
    }

    #[tokio::test]
    async fn invalid_manifest_returns_yaml_error() {
        let dir = tempfile::tempdir().unwrap();
        let repository = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let digest = Digest::new(b"bad manifest");
        fs::create_dir_all(repository.manifest_filepath(&digest).parent().unwrap())
            .await
            .unwrap();
        fs::write(repository.manifest_filepath(&digest), b"not: a manifest")
            .await
            .unwrap();

        assert!(matches!(
            repository.get_manifest(&digest).await,
            Err(ArtifactError::Yaml(_))
        ));
    }

    #[tokio::test]
    async fn filesystem_errors_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let blocked_root = dir.path().join("file");
        fs::write(&blocked_root, b"not a directory").await.unwrap();
        assert!(matches!(
            FilesystemRepository::new(blocked_root).await,
            Err(ArtifactError::Io(_))
        ));

        let repository = FilesystemRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        let digest = Digest::new(b"directory instead of blob");
        fs::create_dir_all(repository.blob_filepath(&digest))
            .await
            .unwrap();
        assert!(matches!(
            repository.get_blob(&digest).await,
            Err(ArtifactError::Io(_))
        ));
    }
}
