use artifact_core::ArtifactError;
use runtime_core::RuntimeError;
use tonic::Status;
use worker::error::WorkerError;

pub fn status(error: &WorkerError) -> Status {
    // Never return filesystem paths, remote credentials, or guest diagnostics.
    tracing::warn!(%error, "Worker invocation failed");
    match error {
        WorkerError::Artifact(ArtifactError::NotFound(_)) => {
            Status::not_found("Artifact not found")
        }
        WorkerError::Artifact(ArtifactError::Remote(_)) => {
            Status::unavailable("Required artifact service unavailable")
        }
        WorkerError::Runtime(RuntimeError::Unsupported(_)) => {
            Status::failed_precondition("Unsupported runtime")
        }
        WorkerError::ShuttingDown => Status::unavailable("Worker shutting down"),
        _ => Status::internal("Worker invocation failed"),
    }
}
