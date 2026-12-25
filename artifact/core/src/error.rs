use thiserror::Error;

use crate::Digest;

#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error("Artifact resource limit exceeded: {0}")]
    ResourceExhausted(&'static str),

    #[error("Invalid artifact resource declaration: {0}")]
    InvalidResources(&'static str),

    #[error("Malformed artifact manifest")]
    MalformedManifest,

    #[error("Artifact download timed out")]
    Timeout,

    #[error("Artifact repository temporarily unavailable: {0}")]
    Unavailable(String),

    #[error("Invalid digest: {0}")]
    InvalidDigest(String),

    #[error("Artifact not found: {0}")]
    NotFound(Digest),

    #[error("Artifact digest mismatch: expected {expected}, got {actual}")]
    DigestMismatch { expected: Digest, actual: Digest },

    #[error("Unsupported manifest schema version: {0}")]
    UnsupportedSchemaVersion(u32),

    #[error("Artifact blob size mismatch: expected {expected}, got {actual}")]
    SizeMismatch { expected: u64, actual: u64 },

    #[error("Artifact storage error: {0}")]
    Storage(String),

    #[error("Unsupported repository operation: {0}")]
    UnsupportedOperation(&'static str),

    #[error(
        "Publication outcome unknown for {digest}: {reason}. Retry the same artifact to confirm publication"
    )]
    PublicationOutcomeUnknown { digest: Digest, reason: String },

    #[error("Remote artifact repository error: {0}")]
    Remote(String),

    #[error("Filesystem error: {0}")]
    Io(#[from] std::io::Error),

    #[error("YAML error: {0}")]
    Yaml(#[from] serde_yaml::Error),
}
