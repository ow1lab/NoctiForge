use thiserror::Error;

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("unsupported WASM feature: {0}")]
    UnsupportedFeature(&'static str),

    #[error("resource exhausted during {0}")]
    ResourceExhausted(&'static str),

    #[error("deadline exceeded during {0}")]
    Timeout(&'static str),

    #[error("artifact is incompatible with Worker policy: {0}")]
    Policy(String),

    #[error("invalid resource policy: {0}")]
    InvalidPolicy(String),

    #[error("Unsupported runtime: {0:?}")]
    Unsupported(crate::RuntimeKind),

    #[error("Failed to start runtime: {0}")]
    Start(String),

    #[error("Execution failed: {0}")]
    Execution(String),

    #[error("Failed to stop runtime: {0}")]
    Stop(String),
}
