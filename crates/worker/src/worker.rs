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
    pub async fn invoke(
        &self,
        artifact: Digest,
        request: InvokeRequest,
    ) -> Result<InvokeResponse, WorkerError> {
        let metadata = self.repository.get_manifest(&artifact).await?;
        let blob = self.repository.get_blob(&metadata.main.digest).await?;
        let blob = if metadata.main.media_type == "application/wasm+zstd" {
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

        let runtime = runtime_core::RuntimeConfig { artifact: blob };
        Ok(self.pool.invoke(key, runtime, request).await?)
    }
}
