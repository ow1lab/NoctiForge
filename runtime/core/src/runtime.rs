use async_trait::async_trait;
use noctiforge_protocol::invocation::{InvokeRequest, InvokeResponse};

use crate::{config::RuntimeConfig, error::RuntimeError};

#[async_trait]
pub trait Runtime: Send + Sync {
    async fn start(&self, config: RuntimeConfig) -> Result<Box<dyn Instance>, RuntimeError>;
}

#[async_trait]
pub trait Instance: Send + Sync {
    async fn invoke(&mut self, payload: InvokeRequest) -> Result<InvokeResponse, RuntimeError>;
    async fn stop(self: Box<Self>) -> Result<(), RuntimeError>;
}
