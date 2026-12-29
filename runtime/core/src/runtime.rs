use async_trait::async_trait;
use noctiforge_protocol::invocation::{InvokeRequest, InvokeResponse};

use crate::{config::RuntimeConfig, error::RuntimeError};

#[async_trait]
pub trait Runtime: Send + Sync {
    async fn start(&self, config: RuntimeConfig) -> Result<Box<dyn Instance>, RuntimeError>;

    /// Cooperatively cancel startup without abandoning underlying blocking work.
    ///
    /// Owners must await completion even after signalling cancellation so their
    /// admission permits cover the actual work lifetime. A `true` watch value
    /// requests cancellation; closing a sender alone does not. Runtimes without
    /// cooperative cancellation support finish their ordinary startup instead.
    async fn start_cancellable(
        &self,
        config: RuntimeConfig,
        _cancelled: tokio::sync::watch::Receiver<bool>,
    ) -> Result<Box<dyn Instance>, RuntimeError> {
        self.start(config).await
    }
}

#[async_trait]
pub trait Instance: Send + Sync {
    async fn invoke(&mut self, payload: InvokeRequest) -> Result<InvokeResponse, RuntimeError>;
    async fn stop(self: Box<Self>) -> Result<(), RuntimeError>;
}
