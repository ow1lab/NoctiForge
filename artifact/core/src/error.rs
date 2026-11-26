use thiserror::Error;

#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error("Invalid digest: {0}")]
    InvalidDigest(String),
}
