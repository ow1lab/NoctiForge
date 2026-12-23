use std::path::PathBuf;

use artifact_core::{
    ArtifactPublication, ArtifactRepository, Digest,
    manifest::{ArtifactManifest, RuntimeSpec},
};
use bytes::Bytes;
use clap::Args;
use color_eyre::eyre::{Ok, Result};
use filesystem::FilesystemRepository;
use tokio::{fs, task};

#[derive(Debug, Args)]
pub struct ImportArgs {
    pub path: PathBuf,
}

pub async fn run(args: &ImportArgs) -> Result {
    let repository = FilesystemRepository::new(super::ARTIFACT_REPOSITORY_PATH.into()).await?;
    let digest = import_artifact(&args.path, &repository).await?;
    println!("{digest}");
    Ok(())
}

async fn import_artifact(path: &PathBuf, repository: &dyn ArtifactRepository) -> Result<Digest> {
    let started = std::time::Instant::now();
    tracing::info!(path = %path.display(), "Importing artifact");
    let content = compress_file(path).await?;
    let blob_digest = Digest::new(&content);
    let size = u64::try_from(content.len())?;
    let manifest = ArtifactManifest {
        schema_version: 1,
        main: artifact_core::manifest::Descriptor {
            digest: blob_digest,
            size,
            media_type: "application/wasm+zstd".to_string(),
        },
        runtime: RuntimeSpec::Wasm,
    };
    let publication = ArtifactPublication::new(manifest.digest()?, manifest, content)?;
    let digest = repository.publish(publication).await?;
    tracing::info!(%digest, %blob_digest, size, elapsed_ms = started.elapsed().as_millis(), "Artifact imported");
    Ok(digest)
}

pub async fn compress_file(path: &PathBuf) -> Result<Bytes> {
    tracing::debug!(path = %path.display(), "Reading artifact for import");
    let content = fs::read(path).await?;

    task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        tracing::debug!(size = content.len(), "Compressing artifact");
        let compressed = zstd::stream::encode_all(content.as_slice(), 3)?;
        tracing::debug!(
            original_size = content.len(),
            compressed_size = compressed.len(),
            elapsed_ms = started.elapsed().as_millis(),
            "Artifact compression completed"
        );
        Ok(Bytes::from(compressed))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_repository::RecordingRepository;
    use artifact_core::ArtifactError;

    #[tokio::test]
    async fn import_publishes_one_complete_compressed_wasm_artifact() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("function.wasm");
        let wasm = b"\0asm\x01\0\0\0";
        fs::write(&path, wasm).await.unwrap();
        let repository = RecordingRepository::default();

        let digest = import_artifact(&path, &repository).await.unwrap();

        let publications = repository.publications.lock().unwrap();
        assert_eq!(publications.len(), 1);
        let publication = publications.first().unwrap();
        assert_eq!(digest, publication.digest());
        assert_eq!(publication.manifest().schema_version, 1);
        assert_eq!(
            publication.manifest().main.media_type,
            "application/wasm+zstd"
        );
        assert!(matches!(publication.manifest().runtime, RuntimeSpec::Wasm));
        let decoded = zstd::stream::decode_all(publication.blob().as_ref()).unwrap();
        assert_eq!(decoded, wasm);
        drop(publications);
        assert_eq!(repository.legacy_writes(), 0);
    }

    #[tokio::test]
    async fn import_remains_complete_after_reopening_the_filesystem_repository() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("function.wasm");
        let wasm = b"\0asm\x01\0\0\0";
        fs::write(&path, wasm).await.unwrap();
        let root = directory.path().join("artifacts");
        let repository = FilesystemRepository::new(root.clone()).await.unwrap();

        let digest = import_artifact(&path, &repository).await.unwrap();
        drop(repository);

        let reopened = FilesystemRepository::new(root).await.unwrap();
        let manifest = reopened.get_manifest(&digest).await.unwrap();
        let blob = reopened.get_blob(&manifest.main.digest).await.unwrap();
        assert_eq!(manifest.digest().unwrap(), digest);
        assert_eq!(manifest.schema_version, 1);
        assert_eq!(manifest.main.media_type, "application/wasm+zstd");
        assert!(matches!(manifest.runtime, RuntimeSpec::Wasm));
        assert_eq!(Digest::new(&blob), manifest.main.digest);
        assert_eq!(u64::try_from(blob.len()).unwrap(), manifest.main.size);
        assert_eq!(zstd::stream::decode_all(blob.as_ref()).unwrap(), wasm);
        assert_eq!(import_artifact(&path, &reopened).await.unwrap(), digest);
    }

    #[tokio::test]
    async fn import_does_not_publish_when_the_input_cannot_be_read() {
        let directory = tempfile::tempdir().unwrap();
        let repository = RecordingRepository::default();

        assert!(
            import_artifact(&directory.path().join("missing.wasm"), &repository)
                .await
                .is_err()
        );
        assert!(repository.publications.lock().unwrap().is_empty());
        assert_eq!(repository.legacy_writes(), 0);
    }

    #[tokio::test]
    async fn import_preserves_unknown_publication_outcome_without_retrying() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("function.wasm");
        fs::write(&path, b"\0asm\x01\0\0\0").await.unwrap();
        let repository = RecordingRepository::with_unknown_outcome();

        let error = import_artifact(&path, &repository).await.unwrap_err();

        let publications = repository.publications.lock().unwrap();
        assert_eq!(publications.len(), 1);
        let digest = publications.first().unwrap().digest();
        drop(publications);
        assert!(matches!(
            error.downcast_ref::<ArtifactError>(),
            Some(ArtifactError::PublicationOutcomeUnknown { digest: actual, .. }) if *actual == digest
        ));
        assert_eq!(repository.legacy_writes(), 0);
    }
}
