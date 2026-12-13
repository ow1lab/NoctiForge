use artifact_core::ArtifactError;
use runtime_core::RuntimeError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error(transparent)]
    Artifact(#[from] ArtifactError),

    #[error(transparent)]
    Runtime(#[from] RuntimeError),

    #[error("Worker is shutting down")]
    ShuttingDown,
}
