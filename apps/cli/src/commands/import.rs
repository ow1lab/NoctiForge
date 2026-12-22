use std::path::PathBuf;

use artifact_core::{
    ArtifactRepository,
    manifest::{ArtifactManifest, RuntimeSpec},
};
use bytes::Bytes;
use color_eyre::eyre::{Ok, Result};
use filesystem::FilesystemRepository;
use tokio::{fs, task};

pub async fn run(path: &PathBuf) -> Result {
    tracing::info!(path = %path.display(), "Importing artifact");
    let content = compress_file(path).await?;
    let artifact = FilesystemRepository::new(super::ARTIFACT_REPOSITORY_PATH.into()).await?;

    let (blob_digest, size) = artifact.put_blob(content).await?;

    let manifest = ArtifactManifest {
        schema_version: 1,
        main: artifact_core::manifest::Descriptor {
            digest: blob_digest,
            size,
            media_type: "application/wasm+zstd".to_string(),
        },
        runtime: RuntimeSpec::Wasm,
    };

    let manifest_digest = artifact.put_manifest(manifest).await?;
    tracing::info!(digest = %manifest_digest, blob_digest = %blob_digest, size, "Artifact imported");
    println!("{manifest_digest}");

    Ok(())
}

pub async fn compress_file(path: &PathBuf) -> Result<Bytes> {
    let content = fs::read(path).await?;

    task::spawn_blocking(move || {
        let compressed = zstd::stream::encode_all(content.as_slice(), 3)?;
        Ok(Bytes::from(compressed))
    })
    .await?
}
