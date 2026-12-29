use std::path::Path;

use artifact_core::{ArtifactRepository, Digest, publish_artifact};
use artifact_remote::RemoteRepository;
use clap::Args;
use color_eyre::eyre::Result;
use filesystem::FilesystemRepository;

#[derive(Debug, Args)]
pub struct PushArgs {
    pub digest: Digest,

    #[command(flatten)]
    pub remote: super::remote::RemoteArgs<true>,
}

pub async fn run(args: &PushArgs, storage_path: &Path) -> Result<()> {
    let remote = args.remote.remote.as_deref().ok_or_else(|| {
        color_eyre::eyre::eyre!("--remote or NOCTIFORGE_ARTIFACT_ENDPOINT is required for push")
    })?;
    let source = FilesystemRepository::new(storage_path.to_path_buf()).await?;
    let destination = RemoteRepository::new(remote.to_owned());
    let digest = push_artifact(&source, &destination, args.digest).await?;
    println!("{digest}");
    Ok(())
}

async fn push_artifact(
    source: &dyn ArtifactRepository,
    destination: &dyn ArtifactRepository,
    digest: Digest,
) -> Result<Digest> {
    let started = std::time::Instant::now();
    tracing::info!(%digest, "Validating and publishing local artifact");
    let digest = publish_artifact(source, destination, digest).await?;
    tracing::info!(%digest, elapsed_ms = started.elapsed().as_millis(), "Artifact pushed");
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_repository::RecordingRepository;
    use artifact_core::{
        ArtifactError, ArtifactPublication,
        manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
    };
    use bytes::Bytes;

    fn local_artifact() -> ArtifactPublication {
        let blob = Bytes::from_static(b"compressed wasm");
        let manifest = ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest: Digest::new(&blob),
                size: u64::try_from(blob.len()).unwrap(),
                media_type: "application/wasm+zstd".into(),
            },
            runtime: RuntimeSpec::Wasm,
            resources: None,
        };
        ArtifactPublication::new(manifest.digest().unwrap(), manifest, blob).unwrap()
    }

    #[tokio::test]
    async fn push_publishes_the_local_artifact_once_without_legacy_writes() {
        let artifact = local_artifact();
        let digest = artifact.digest();
        let expected_manifest = artifact.manifest_content().to_vec();
        let expected_blob = artifact.blob().clone();
        let source = RecordingRepository::with_artifact(artifact);
        let destination = RecordingRepository::default();

        assert_eq!(
            push_artifact(&source, &destination, digest).await.unwrap(),
            digest
        );

        let publications = destination.publications.lock().unwrap();
        assert_eq!(publications.len(), 1);
        let publication = publications.first().unwrap();
        assert_eq!(publication.digest(), digest);
        assert_eq!(publication.manifest_content(), expected_manifest);
        assert_eq!(publication.blob(), &expected_blob);
        drop(publications);
        assert_eq!(source.legacy_writes(), 0);
        assert_eq!(destination.legacy_writes(), 0);
    }

    #[tokio::test]
    async fn push_validates_cached_manifest_before_destination_publication() {
        let blob = Bytes::from_static(b"compressed wasm");
        let size = u64::try_from(blob.len()).unwrap();
        for (schema_version, declared_size) in [(2, size), (1, u64::MAX)] {
            let directory = tempfile::tempdir().unwrap();
            let source = FilesystemRepository::new(directory.path().to_path_buf())
                .await
                .unwrap();
            let (blob_digest, _) = source.put_blob(blob.clone()).await.unwrap();
            // Independent cache writes permit manifests that publication must reject.
            let digest = source
                .put_manifest(ArtifactManifest {
                    schema_version,
                    main: Descriptor {
                        digest: blob_digest,
                        size: declared_size,
                        media_type: "application/wasm+zstd".into(),
                    },
                    runtime: RuntimeSpec::Wasm,
                    resources: None,
                })
                .await
                .unwrap();
            let destination = RecordingRepository::default();

            let error = push_artifact(&source, &destination, digest)
                .await
                .unwrap_err();

            if schema_version == 2 {
                assert!(matches!(
                    error.downcast_ref::<ArtifactError>(),
                    Some(ArtifactError::UnsupportedSchemaVersion(2))
                ));
            } else {
                assert!(matches!(
                    error.downcast_ref::<ArtifactError>(),
                    Some(ArtifactError::SizeMismatch { expected, actual })
                        if *expected == declared_size && *actual == size
                ));
            }
            assert!(destination.publications.lock().unwrap().is_empty());
            assert_eq!(destination.legacy_writes(), 0);
        }
    }

    #[tokio::test]
    async fn push_rejects_corrupt_sqlite_blob_before_destination_publication() {
        let directory = tempfile::tempdir().unwrap();
        let source = FilesystemRepository::new(directory.path().to_path_buf())
            .await
            .unwrap();
        let blob = Bytes::from_static(b"compressed wasm");
        let (blob_digest, size) = source.put_blob(blob).await.unwrap();
        let digest = source
            .put_manifest(ArtifactManifest {
                schema_version: 1,
                main: Descriptor {
                    digest: blob_digest,
                    size,
                    media_type: "application/wasm+zstd".into(),
                },
                runtime: RuntimeSpec::Wasm,
                resources: None,
            })
            .await
            .unwrap();
        let corrupt_blob = b"corrupted wasm";
        let connection =
            rusqlite::Connection::open(directory.path().join("publication/artifacts.sqlite3"))
                .unwrap();
        connection
            .execute(
                "UPDATE blobs SET content = ?1 WHERE digest = ?2",
                rusqlite::params![corrupt_blob.as_slice(), blob_digest.to_string()],
            )
            .unwrap();
        drop(connection);
        let destination = RecordingRepository::default();

        let error = push_artifact(&source, &destination, digest)
            .await
            .unwrap_err();

        assert!(matches!(
            error.downcast_ref::<ArtifactError>(),
            Some(ArtifactError::DigestMismatch { expected, actual })
                if *expected == blob_digest && *actual == Digest::new(corrupt_blob)
        ));
        assert!(destination.publications.lock().unwrap().is_empty());
        assert_eq!(destination.legacy_writes(), 0);
    }

    #[tokio::test]
    async fn push_preserves_unknown_publication_outcome_without_retrying() {
        let artifact = local_artifact();
        let digest = artifact.digest();
        let source = RecordingRepository::with_artifact(artifact);
        let destination = RecordingRepository::with_unknown_outcome();

        let error = push_artifact(&source, &destination, digest)
            .await
            .unwrap_err();

        assert!(matches!(
            error.downcast_ref::<ArtifactError>(),
            Some(ArtifactError::PublicationOutcomeUnknown { digest: actual, .. }) if *actual == digest
        ));
        assert_eq!(destination.publications.lock().unwrap().len(), 1);
        assert_eq!(source.legacy_writes(), 0);
        assert_eq!(destination.legacy_writes(), 0);
    }
}
