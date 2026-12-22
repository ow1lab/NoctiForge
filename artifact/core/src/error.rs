use thiserror::Error;

use crate::Digest;

#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error("Invalid digest: {0}")]
    InvalidDigest(String),

    #[error("Artifact not found: {0}")]
    NotFound(Digest),

    #[error("Artifact digest mismatch: expected {expected}, got {actual}")]
    DigestMismatch { expected: Digest, actual: Digest },

    #[error("Remote artifact repository error: {0}")]
    Remote(String),

    #[error("Filesystem error: {0}")]
    Io(#[from] std::io::Error),

    #[error("YAML error: {0}")]
    Yaml(#[from] serde_yaml::Error),
}
