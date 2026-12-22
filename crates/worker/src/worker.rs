use std::sync::Arc;

use artifact_core::{ArtifactRepository, Digest};
use runtime_core::{InvokeRequest, InvokeResponse, RuntimeError, RuntimeKind};

use crate::{
    error::WorkerError,
    pool::{InstancePool, PoolKey},
};

pub struct Worker {
    pool: InstancePool,
    repository: Arc<dyn ArtifactRepository>,
}

impl Worker {
    pub fn new(pool: InstancePool, repository: Arc<dyn ArtifactRepository>) -> Self {
        Self { pool, repository }
    }

    /// Invokes the artifact with the given request using a pooled runtime instance.
    ///
    /// # Errors
    ///
    /// Returns an error if fetching the artifact manifest or blob fails, or if the
    /// runtime pool cannot execute the request.
    #[tracing::instrument(level = "debug", skip_all, fields(%artifact))]
    pub async fn invoke(
        &self,
        artifact: Digest,
        request: InvokeRequest,
    ) -> Result<InvokeResponse, WorkerError> {
        let started = std::time::Instant::now();
        tracing::debug!(%artifact, "Resolving invocation artifacts");
        let metadata = self.repository.get_manifest(&artifact).await?;
        let blob = self.repository.get_blob(&metadata.main.digest).await?;
        let blob = if metadata.main.media_type == "application/wasm+zstd" {
            tracing::debug!(%artifact, compressed_size = blob.len(), "Decompressing WASM artifact");
            tokio::task::spawn_blocking(move || zstd::stream::decode_all(blob.as_ref()))
                .await
                .map_err(|error| {
                    RuntimeError::Start(format!("artifact decompression task failed: {error}"))
                })?
                .map_err(|error| {
                    RuntimeError::Start(format!("failed to decompress artifact: {error}"))
                })?
                .into()
        } else {
            blob
        };

        let key = PoolKey {
            runtime: match metadata.runtime {
                artifact_core::manifest::RuntimeSpec::Wasm => RuntimeKind::Wasm,
            },
            artifact,
        };

        tracing::info!(%artifact, runtime = ?key.runtime, "Executing artifact locally");
        tracing::debug!(%artifact, module_size = blob.len(), "Artifact prepared for execution");
        let runtime = runtime_core::RuntimeConfig { artifact: blob };
        let response = self.pool.invoke(key, runtime, request).await?;
        tracing::debug!(%artifact, elapsed_ms = started.elapsed().as_millis(), "Worker invocation finished");
        Ok(response)
    }
}
