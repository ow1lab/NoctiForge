use artifact_core::ArtifactError;
use runtime_core::RuntimeError;

use crate::error::WorkerError;

/// Stable public categories shared by transports and the local CLI.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FailureCategory {
    NotFound,
    Unavailable,
    FailedPrecondition,
    ResourceExhausted,
    DeadlineExceeded,
    InvalidArgument,
    Internal,
}

impl WorkerError {
    #[must_use]
    pub const fn category(&self) -> FailureCategory {
        match self {
            Self::Artifact(ArtifactError::NotFound(_)) => FailureCategory::NotFound,
            Self::Artifact(ArtifactError::Remote(_) | ArtifactError::Unavailable(_))
            | Self::ShuttingDown => FailureCategory::Unavailable,
            Self::Runtime(
                RuntimeError::Unsupported(_)
                | RuntimeError::UnsupportedFeature(_)
                | RuntimeError::Policy(_),
            )
            | Self::Artifact(ArtifactError::UnsupportedSchemaVersion(_)) => {
                FailureCategory::FailedPrecondition
            }
            Self::Runtime(RuntimeError::ResourceExhausted(_))
            | Self::Artifact(ArtifactError::ResourceExhausted(_)) => {
                FailureCategory::ResourceExhausted
            }
            Self::Runtime(RuntimeError::Timeout(_)) | Self::Artifact(ArtifactError::Timeout) => {
                FailureCategory::DeadlineExceeded
            }
            Self::InvalidInvocationId
            | Self::Runtime(RuntimeError::InvalidPolicy(_))
            | Self::Artifact(
                ArtifactError::InvalidResources(_)
                | ArtifactError::MalformedManifest
                | ArtifactError::Yaml(_),
            ) => FailureCategory::InvalidArgument,
            _ => FailureCategory::Internal,
        }
    }

    /// Sanitized description; never embeds guest, remote or storage diagnostics.
    #[must_use]
    pub fn public_message(&self) -> String {
        match self {
            Self::InvalidInvocationId => {
                "INVALID_ARGUMENT: a valid UUID Invocation ID is required".into()
            }
            Self::Runtime(RuntimeError::UnsupportedFeature(feature)) => {
                format!("FAILED_PRECONDITION: unsupported runtime feature: {feature}")
            }
            Self::Runtime(RuntimeError::Timeout(phase)) => {
                format!("DEADLINE_EXCEEDED: {phase} timed out")
            }
            Self::Runtime(RuntimeError::ResourceExhausted(resource))
            | Self::Artifact(ArtifactError::ResourceExhausted(resource)) => {
                format!("RESOURCE_EXHAUSTED: {resource} limit exceeded")
            }
            Self::Artifact(ArtifactError::Timeout) => {
                "DEADLINE_EXCEEDED: artifact download timed out".into()
            }
            _ => match self.category() {
                FailureCategory::NotFound => "NOT_FOUND: artifact not found",
                FailureCategory::Unavailable => {
                    "UNAVAILABLE: worker or required artifact service unavailable"
                }
                FailureCategory::FailedPrecondition => {
                    "FAILED_PRECONDITION: artifact is incompatible with Worker policy or runtime"
                }
                FailureCategory::ResourceExhausted => "RESOURCE_EXHAUSTED: resource limit exceeded",
                FailureCategory::DeadlineExceeded => {
                    "DEADLINE_EXCEEDED: invocation phase timed out"
                }
                FailureCategory::InvalidArgument => {
                    "INVALID_ARGUMENT: malformed manifest or resource policy"
                }
                FailureCategory::Internal => "INTERNAL: Worker invocation failed",
            }
            .into(),
        }
    }
}
