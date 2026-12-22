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
    shutdown: tokio::sync::watch::Sender<bool>,
    shutdown_lock: tokio::sync::Mutex<()>,
}

impl Worker {
    pub fn new(pool: InstancePool, repository: Arc<dyn ArtifactRepository>) -> Self {
        Self {
            pool,
            repository,
            shutdown: tokio::sync::watch::channel(false).0,
            shutdown_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Available execution slots from the existing instance pool.
    #[must_use]
    pub fn available_capacity(&self) -> usize {
        self.pool.available_capacity()
    }

    /// Remove expired instances from the shared pool.
    pub async fn cleanup_idle(&self) {
        self.pool.cleanup_idle().await;
    }

    /// Stop idle instances after the transport has drained active requests.
    pub async fn shutdown(&self) {
        self.shutdown.send_replace(true);
        let shutdown = self.shutdown_lock.lock().await;
        self.pool.shutdown().await;
        drop(shutdown);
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
        let mut shutdown = self.shutdown.subscribe();
        if *shutdown.borrow() {
            return Err(WorkerError::ShuttingDown);
        }
        tokio::select! {
            biased;
            _ = shutdown.changed() => Err(WorkerError::ShuttingDown),
            result = self.invoke_inner(artifact, request) => result,
        }
    }

    async fn invoke_inner(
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
