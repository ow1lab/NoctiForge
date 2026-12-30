use std::{future::Future, io::Read, sync::Arc, time::Duration};

use artifact_core::{ArtifactError, ArtifactReadLimits, ArtifactRepository, Digest};
use prost::Message;
use runtime_core::{InvokeRequest, InvokeResponse, RuntimeError, RuntimeKind};
use tracing::Instrument;

use crate::{
    error::WorkerError,
    policy::{Admission, WorkerPolicy},
    pool::{InstancePool, PoolKey},
};

pub struct Worker {
    pool: InstancePool,
    repository: Arc<dyn ArtifactRepository>,
    policy: WorkerPolicy,
    preparations: Arc<tokio::sync::Semaphore>,
    shutdown: tokio::sync::watch::Sender<bool>,
    shutdown_lock: tokio::sync::Mutex<()>,
}

impl Worker {
    pub fn new(pool: InstancePool, repository: Arc<dyn ArtifactRepository>) -> Self {
        let policy = WorkerPolicy::default();
        Self::build(pool, repository, policy)
    }

    /// Constructs a Worker with immutable operator-owned resource limits.
    ///
    /// # Errors
    /// Rejects invalid finite budgets or defaults exceeding ceilings.
    pub fn with_policy(
        pool: InstancePool,
        repository: Arc<dyn ArtifactRepository>,
        policy: WorkerPolicy,
    ) -> Result<Self, WorkerError> {
        policy.validate()?;
        Ok(Self::build(pool, repository, policy))
    }

    fn build(
        mut pool: InstancePool,
        repository: Arc<dyn ArtifactRepository>,
        policy: WorkerPolicy,
    ) -> Self {
        pool.configure_resources(&policy);
        Self {
            pool,
            repository,
            preparations: Arc::new(tokio::sync::Semaphore::new(policy.preparation_concurrency)),
            policy,
            shutdown: tokio::sync::watch::channel(false).0,
            shutdown_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Complete serialized invocation-request allowance (excluding routing envelope).
    #[must_use]
    pub const fn request_limit(&self) -> usize {
        self.policy.defaults.request_bytes
    }

    /// Largest artifact-requestable complete serialized invocation response.
    #[must_use]
    pub const fn response_limit(&self) -> usize {
        self.policy.ceilings.response_bytes
    }

    #[must_use]
    pub fn available_capacity(&self) -> usize {
        self.pool.available_capacity()
    }

    pub async fn cleanup_idle(&self) {
        self.pool.cleanup_idle().await;
    }

    pub async fn shutdown(&self) {
        self.shutdown.send_replace(true);
        let shutdown = self.shutdown_lock.lock().await;
        self.pool.shutdown().await;
        // Blocking decompression retains a preparation permit until real completion.
        if let Ok(permits) = Arc::clone(&self.preparations)
            .acquire_many_owned(
                u32::try_from(self.policy.preparation_concurrency).unwrap_or(u32::MAX),
            )
            .await
        {
            self.preparations.close();
            drop(permits);
        }
        drop(shutdown);
    }

    /// Invoke an immutable artifact using the same policy for all entrypoints.
    ///
    /// # Errors
    /// Returns typed repository, policy, resource, timeout, and runtime failures.
    pub async fn invoke(
        &self,
        artifact: Digest,
        request: InvokeRequest,
    ) -> Result<InvokeResponse, WorkerError> {
        let id = request
            .context
            .as_ref()
            .map(|context| context.invocation_id.as_str())
            .filter(|id| noctiforge_observability::validate_id(id))
            .ok_or(WorkerError::InvalidInvocationId)?
            .to_owned();
        noctiforge_observability::scope(id, async {
            let mut operation = noctiforge_observability::Operation::new("worker.execute");
            tracing::info!(%artifact, "Worker invocation started");
            let mut shutdown = self.shutdown.subscribe();
            let result = if *shutdown.borrow() {
                Err(WorkerError::ShuttingDown)
            } else {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => Err(WorkerError::ShuttingDown),
                    result = self.invoke_inner(artifact, request) => result,
                }
            };
            let outcome = match &result {
                Ok(response) if matches!(response.result, Some(noctiforge_protocol::invocation::invoke_response::Result::Problem(_))) => "function_problem",
                Ok(_) => "success",
                Err(error) => {
                    tracing::warn!(%artifact, category = ?error.category(), "Worker invocation failed");
                    match error.category() {
                        crate::FailureCategory::DeadlineExceeded => "deadline_exceeded",
                        _ => "failure",
                    }
                }
            };
            operation.finish(outcome);
            result
        }.instrument(tracing::info_span!("worker_invoke", artifact_digest = %artifact))).await
    }

    async fn invoke_inner(
        &self,
        artifact: Digest,
        request: InvokeRequest,
    ) -> Result<InvokeResponse, WorkerError> {
        // Inspect the entire envelope before encoding or fetching artifacts.
        if request.encoded_len() > self.policy.defaults.request_bytes {
            return Err(RuntimeError::ResourceExhausted("request").into());
        }
        let mut admission = Admission::new(self.policy.admission_timeout);
        let preparation: artifact_core::WorkLease =
            Arc::new(admission.acquire(&self.preparations).await?);
        let mut resolution = noctiforge_observability::Operation::new("artifact.resolve");
        tracing::info!(%artifact, "Resolving invocation artifact");
        let resolved = self.prepare(artifact, preparation).await;
        resolution.finish(if resolved.is_ok() {
            "success"
        } else {
            "failure"
        });
        let (key, config) = resolved?;
        Ok(self
            .pool
            .invoke_admitted(key, config, request, &mut admission)
            .await?)
    }

    async fn prepare(
        &self,
        artifact: Digest,
        preparation: artifact_core::WorkLease,
    ) -> Result<(PoolKey, runtime_core::RuntimeConfig), WorkerError> {
        let read_limits = ArtifactReadLimits {
            manifest_bytes: self.policy.manifest_bytes,
            blob_bytes: self.policy.blob_bytes,
        };
        let metadata = fetch(
            || {
                self.repository.get_manifest_leased(
                    &artifact,
                    read_limits,
                    Arc::clone(&preparation),
                )
            },
            "manifest fetch",
        )
        .await?;
        metadata.validate()?;
        if metadata.schema_version != 1 {
            return Err(ArtifactError::UnsupportedSchemaVersion(metadata.schema_version).into());
        }
        let limits = self.policy.resolve(metadata.resources.as_ref())?;
        let blob = fetch(
            || {
                self.repository.get_blob_leased(
                    &metadata.main.digest,
                    self.policy.blob_bytes,
                    Arc::clone(&preparation),
                )
            },
            "blob fetch",
        )
        .await?;
        let actual_size = u64::try_from(blob.len())
            .map_err(|_| RuntimeError::ResourceExhausted("stored artifact"))?;
        if actual_size != metadata.main.size {
            return Err(ArtifactError::SizeMismatch {
                expected: metadata.main.size,
                actual: actual_size,
            }
            .into());
        }
        self.repository
            .cache_manifest_leased(&artifact, metadata.clone(), Arc::clone(&preparation))
            .await?;
        let module_limit = self.policy.module_bytes;
        let blob = if metadata.main.media_type == "application/wasm+zstd" {
            // Ownership moves into the blocking job. Dropping this request or its
            // JoinHandle cannot free preparation capacity while decoding continues.
            let span = tracing::Span::current();
            tokio::task::spawn_blocking(move || {
                let _entered = span.enter();
                let _preparation = preparation;
                let decoder = zstd::stream::read::Decoder::new(blob.as_ref()).map_err(|error| {
                    RuntimeError::Start(format!("artifact decompression: {error}"))
                })?;
                let bound = u64::try_from(module_limit)
                    .unwrap_or(u64::MAX)
                    .saturating_add(1);
                let mut output = Vec::new();
                decoder
                    .take(bound)
                    .read_to_end(&mut output)
                    .map_err(|error| {
                        RuntimeError::Start(format!("artifact decompression: {error}"))
                    })?;
                if output.len() > module_limit {
                    return Err(RuntimeError::ResourceExhausted("decoded artifact"));
                }
                Ok(output.into())
            })
            .await
            .map_err(|error| RuntimeError::Start(format!("decompression task: {error}")))??
        } else {
            if blob.len() > module_limit {
                return Err(RuntimeError::ResourceExhausted("decoded artifact").into());
            }
            drop(preparation);
            blob
        };
        let key = PoolKey {
            runtime: match metadata.runtime {
                artifact_core::manifest::RuntimeSpec::Wasm => RuntimeKind::Wasm,
            },
            artifact,
        };
        Ok((
            key,
            runtime_core::RuntimeConfig {
                artifact: blob,
                limits,
            },
        ))
    }
}

/// One retry loop per logical read. Repository adapters must not independently
/// retry: only typed transient failures qualify, never integrity or format errors.
async fn fetch<T, F, Fut>(mut read: F, phase: &'static str) -> Result<T, WorkerError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, ArtifactError>>,
{
    for seconds in [1, 3, 5] {
        match tokio::time::timeout(Duration::from_secs(seconds), read()).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(ArtifactError::Unavailable(message))) => {
                if seconds == 5 {
                    return Err(ArtifactError::Unavailable(message).into());
                }
            }
            Ok(Err(ArtifactError::Timeout)) | Err(_) => {
                if seconds == 5 {
                    return Err(RuntimeError::Timeout(phase).into());
                }
            }
            Ok(Err(error)) => return Err(error.into()),
        }
    }
    Err(RuntimeError::Timeout(phase).into())
}
