use std::path::{Path, PathBuf};

use artifact_core::{
    ArtifactPublication, ArtifactRepository, Digest,
    manifest::{ArtifactManifest, ArtifactResources, RuntimeSpec},
};
use bytes::Bytes;
use clap::Args;
use color_eyre::eyre::{Ok, Result, WrapErr, eyre};
use filesystem::FilesystemRepository;
use tokio::{fs, task};

#[derive(Debug, Args)]
pub struct ImportArgs {
    pub path: PathBuf,
    /// YAML authoring template. Generated descriptor fields are replaced.
    #[arg(long)]
    pub manifest_template: Option<PathBuf>,
}

#[derive(Default, serde::Deserialize)]
struct ManifestTemplate {
    #[serde(default, deserialize_with = "declared_resources")]
    resources: Option<ArtifactResources>,
}

fn declared_resources<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<ArtifactResources>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    <ArtifactResources as serde::Deserialize>::deserialize(deserializer).map(Some)
}

pub async fn run(args: &ImportArgs, storage_path: &Path) -> Result {
    let repository = FilesystemRepository::new(storage_path.to_path_buf()).await?;
    let digest = import_artifact(&args.path, args.manifest_template.as_ref(), &repository).await?;
    println!("{digest}");
    Ok(())
}

async fn import_artifact(
    path: &PathBuf,
    template: Option<&PathBuf>,
    repository: &dyn ArtifactRepository,
) -> Result<Digest> {
    let template: ManifestTemplate = if let Some(template) = template {
        let content = fs::read(template).await.wrap_err_with(|| {
            format!("Failed to read manifest template '{}'", template.display())
        })?;
        let parsed: ManifestTemplate = serde_yaml::from_slice(&content).map_err(|_| {
            eyre!(
                "INVALID_ARGUMENT: malformed manifest template '{}'",
                template.display()
            )
        })?;
        if let Some(resources) = &parsed.resources {
            resources.validate().map_err(|_| {
                eyre!(
                    "INVALID_ARGUMENT: malformed artifact resource declaration in '{}'",
                    template.display()
                )
            })?;
        }
        parsed
    } else {
        ManifestTemplate::default()
    };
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
        resources: template.resources,
    };
    let publication = ArtifactPublication::new(manifest.digest()?, manifest, content)?;
    let digest = repository.publish(publication).await?;
    tracing::info!(%digest, %blob_digest, size, elapsed_ms = started.elapsed().as_millis(), "Artifact imported");
    Ok(digest)
}

pub async fn compress_file(path: &PathBuf) -> Result<Bytes> {
    tracing::debug!(path = %path.display(), "Reading artifact for import");
    let content = fs::read(path)
        .await
        .wrap_err_with(|| format!("Failed to read artifact input '{}'", path.display()))?;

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
    async fn template_import_preserves_input_and_changes_artifact_identity() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("function.wasm");
        let template = directory.path().join("artifact.yaml");
        fs::write(&path, b"\0asm\x01\0\0\0").await.unwrap();
        let source = "resources:\n  memory_bytes: 131072\n  handler_fuel: 1000\n";
        fs::write(&template, source).await.unwrap();
        let repository = RecordingRepository::default();
        let plain = import_artifact(&path, None, &repository).await.unwrap();
        let declared = import_artifact(&path, Some(&template), &repository)
            .await
            .unwrap();
        assert_ne!(plain, declared);
        assert_eq!(fs::read_to_string(&template).await.unwrap(), source);
        {
            let publications = repository.publications.lock().unwrap();
            let manifest = publications.last().unwrap().manifest();
            assert_eq!(manifest.schema_version, 1);
            assert_eq!(
                manifest.main.digest,
                Digest::new(publications.last().unwrap().blob())
            );
            let resources = manifest.resources.as_ref().unwrap();
            assert_eq!(resources.memory_bytes, Some(131_072));
            assert_eq!(resources.handler_fuel, Some(1000));
            assert_eq!(resources.handler_timeout_ms, None);
        }
        fs::write(&template, "resources:\n  handler_fuel: 2000\n")
            .await
            .unwrap();
        assert_ne!(
            declared,
            import_artifact(&path, Some(&template), &repository)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn invalid_template_is_rejected_without_publication() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("function.wasm");
        let template = directory.path().join("artifact.yaml");
        fs::write(&path, b"\0asm\x01\0\0\0").await.unwrap();
        for source in [
            "resources:\n  handler_fuel: 0\n",
            "resources:\n  memory_bytes: -1\n",
            "resources:\n  handler_fuel: 18446744073709551616\n",
            "resources:\n  handler_fuel: nope\n",
            "resources: null\n",
            "resources:\n  handler_fuel: null\n",
        ] {
            fs::write(&template, source).await.unwrap();
            let repository = RecordingRepository::default();
            assert!(
                import_artifact(&path, Some(&template), &repository)
                    .await
                    .is_err(),
                "{source}"
            );
            assert!(repository.publications.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn import_publishes_one_complete_compressed_wasm_artifact() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("function.wasm");
        let wasm = b"\0asm\x01\0\0\0";
        fs::write(&path, wasm).await.unwrap();
        let repository = RecordingRepository::default();

        let digest = import_artifact(&path, None, &repository).await.unwrap();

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

        let digest = import_artifact(&path, None, &repository).await.unwrap();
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
        assert_eq!(
            import_artifact(&path, None, &reopened).await.unwrap(),
            digest
        );
    }

    #[tokio::test]
    async fn import_does_not_publish_when_the_input_cannot_be_read() {
        let directory = tempfile::tempdir().unwrap();
        let repository = RecordingRepository::default();

        assert!(
            import_artifact(&directory.path().join("missing.wasm"), None, &repository)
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

        let error = import_artifact(&path, None, &repository).await.unwrap_err();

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
