use artifact_core::{ArtifactRepository, Digest, manifest::ArtifactManifest};
use bytes::Bytes;
use clap::Args;
use color_eyre::eyre::{Result, WrapErr, ensure};
use filesystem::FilesystemRepository;
use noctiforge_protocol::artifact::{
    PutBlobRequest, PutManifestRequest, artifact_service_client::ArtifactServiceClient,
};

#[derive(Debug, Args)]
pub struct PushArgs {
    pub digest: Digest,

    #[command(flatten)]
    pub remote: super::remote::RemoteArgs<true>,
}

pub async fn run(args: &PushArgs) -> Result<()> {
    let remote = args.remote.remote.as_deref().ok_or_else(|| {
        color_eyre::eyre::eyre!("--remote or NOCTIFORGE_ARTIFACT_ENDPOINT is required for push")
    })?;
    tracing::info!(digest = %args.digest, "Loading local artifact");
    let artifact = LocalArtifact::load(args.digest).await?;
    artifact.validate()?;
    tracing::info!(digest = %args.digest, "Local artifact validated");
    let digest = artifact.upload(remote).await?;

    println!("{digest}");
    Ok(())
}

struct LocalArtifact {
    digest: Digest,
    manifest: ArtifactManifest,
    manifest_content: Vec<u8>,
    blob: Bytes,
}

impl LocalArtifact {
    async fn load(digest: Digest) -> Result<Self> {
        let repository = FilesystemRepository::new(super::ARTIFACT_REPOSITORY_PATH.into()).await?;
        let manifest = repository
            .get_manifest(&digest)
            .await
            .wrap_err("Failed to load local manifest")?;
        let blob = repository
            .get_blob(&manifest.main.digest)
            .await
            .wrap_err("Failed to load local blob")?;
        let manifest_content = serde_yaml::to_string(&manifest)?.into_bytes();
        tracing::debug!(%digest, blob_digest = %manifest.main.digest, blob_size = blob.len(), manifest_size = manifest_content.len(), "Loaded artifact for publication");

        Ok(Self {
            digest,
            manifest,
            manifest_content,
            blob,
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            Digest::new(&self.blob) == self.manifest.main.digest,
            "Local blob content does not match the manifest digest"
        );
        ensure!(
            u64::try_from(self.blob.len())? == self.manifest.main.size,
            "Local blob size does not match the manifest descriptor"
        );
        ensure!(
            Digest::new(&self.manifest_content) == self.digest,
            "Local manifest content does not match the requested digest"
        );
        Ok(())
    }

    async fn upload(self, remote: &str) -> Result<String> {
        let started = std::time::Instant::now();
        tracing::info!("Connecting to artifact server");
        let mut client = ArtifactServiceClient::connect(remote.to_owned())
            .await
            .wrap_err_with(|| format!("Failed to connect to artifact server at {remote}"))?;

        tracing::info!("Connected to artifact server");

        // The server requires the referenced blob to exist before storing the manifest.
        tracing::info!(digest = %self.manifest.main.digest, size = self.manifest.main.size, "Uploading blob");
        let response = client
            .put_blob(PutBlobRequest {
                content: self.blob.into(),
            })
            .await
            .wrap_err("Failed to upload blob")?
            .into_inner();
        ensure!(
            response.digest.parse::<Digest>()? == self.manifest.main.digest,
            "Artifact server returned an unexpected blob digest"
        );

        tracing::info!(digest = %self.manifest.main.digest, "Blob uploaded");
        tracing::info!(digest = %self.digest, "Uploading manifest");
        let response = client
            .put_manifest(PutManifestRequest {
                content: self.manifest_content,
            })
            .await
            .wrap_err("Failed to upload manifest")?
            .into_inner();
        ensure!(
            response.digest.parse::<Digest>()? == self.digest,
            "Artifact server returned an unexpected manifest digest"
        );

        tracing::info!(digest = %self.digest, elapsed_ms = started.elapsed().as_millis(), "Artifact pushed");
        Ok(response.digest)
    }
}
