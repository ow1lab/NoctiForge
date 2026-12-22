use std::path::PathBuf;

use artifact_core::{
    ArtifactRepository,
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
    let path = &args.path;
    let started = std::time::Instant::now();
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
    tracing::info!(digest = %manifest_digest, blob_digest = %blob_digest, size, elapsed_ms = started.elapsed().as_millis(), "Artifact imported");
    println!("{manifest_digest}");

    Ok(())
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
