use std::sync::Arc;

use artifact_core::Digest;
use noctiforge_protocol::{
    invocation::InvokeResponse,
    worker::{InvokeRequest, worker_service_server::WorkerService},
};
use tonic::{Request, Response, Status};
use worker::worker::Worker;

pub struct Service {
    worker: Arc<Worker>,
}

impl Service {
    pub const fn new(worker: Arc<Worker>) -> Self {
        Self { worker }
    }
}

#[tonic::async_trait]
impl WorkerService for Service {
    async fn invoke(
        &self,
        request: Request<InvokeRequest>,
    ) -> Result<Response<InvokeResponse>, Status> {
        let request = request.into_inner();
        let invocation = request
            .invocation
            .ok_or_else(|| Status::invalid_argument("Missing invocation request"))?;
        let id = invocation
            .context
            .as_ref()
            .map(|context| context.invocation_id.as_str())
            .filter(|id| noctiforge_observability::validate_id(id))
            .ok_or_else(|| Status::invalid_argument("A valid UUID Invocation ID is required"))?
            .to_owned();
        noctiforge_observability::scope(id, async {
            let digest: Digest = request
                .digest
                .parse()
                .map_err(|_| Status::invalid_argument("Invalid artifact digest"))?;
            self.worker
                .invoke(digest, invocation)
                .await
                .map(Response::new)
                .map_err(|error| crate::error::status(&error))
        })
        .await
    }
}
