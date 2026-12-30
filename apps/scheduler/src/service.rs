use noctiforge_observability::{Operation, scope, validate_id};
use noctiforge_protocol::{
    invocation::InvokeResponse,
    scheduler::{
        HeartbeatRequest, HeartbeatResponse, InvokeRequest, RegisterWorkerRequest,
        RegisterWorkerResponse, UnregisterWorkerRequest, UnregisterWorkerResponse,
        scheduler_service_server::SchedulerService,
    },
    worker::{self, worker_service_client::WorkerServiceClient},
};
use scheduler::{Registry, Worker};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tonic::{
    Request, Response, Status,
    transport::{Channel, Endpoint},
};
use tracing::Instrument;

pub type Workers = Registry<WorkerServiceClient<Channel>>;
pub struct Service {
    pub registry: Arc<Workers>,
    pub heartbeat_timeout: Duration,
    pub invocation_timeout: Duration,
}
static SESSIONS: AtomicU64 = AtomicU64::new(0);

fn timeout(request: &Request<InvokeRequest>) -> Result<Option<Duration>, Status> {
    let Some(value) = request.metadata().get("grpc-timeout") else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| Status::invalid_argument("Invalid deadline"))?;
    if value.len() < 2 || value.len() > 9 {
        return Err(Status::invalid_argument("Invalid deadline"));
    }
    let (number, unit) = value.split_at(value.len().saturating_sub(1));
    let number: u64 = number
        .parse()
        .map_err(|_| Status::invalid_argument("Invalid deadline"))?;
    let duration = match unit {
        "H" => Duration::from_secs(number.saturating_mul(3600)),
        "M" => Duration::from_secs(number.saturating_mul(60)),
        "S" => Duration::from_secs(number),
        "m" => Duration::from_millis(number),
        "u" => Duration::from_micros(number),
        "n" => Duration::from_nanos(number),
        _ => return Err(Status::invalid_argument("Invalid deadline")),
    };
    Ok(Some(duration))
}
impl Service {
    async fn invoke_inner(
        &self,
        request: Request<InvokeRequest>,
    ) -> Result<Response<InvokeResponse>, Status> {
        let started = tokio::time::Instant::now();
        let limit = timeout(&request)?
            .unwrap_or(self.invocation_timeout)
            .min(self.invocation_timeout);
        let (metadata, extensions, request) = request.into_parts();
        let _: artifact_core::Digest = request
            .digest
            .parse()
            .map_err(|_| Status::invalid_argument("Invalid artifact digest"))?;
        // Digest-only requests do not supply runtime metadata. Compatibility is
        // checked by the worker, never inferred by fetching artifacts here.
        tracing::Span::current().record("artifact_digest", &request.digest);
        let reservation = self.registry.reserve(None).map_err(crate::error::status)?;
        tracing::Span::current().record("worker_id", &reservation.id);
        tracing::info!(event = "worker_selected", "Worker selected for invocation");
        let mut client = reservation.connection.clone();
        let mut forwarded = Request::from_parts(
            metadata,
            extensions,
            worker::InvokeRequest {
                digest: request.digest,
                invocation: request.invocation,
            },
        );
        let remaining = limit.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(Status::deadline_exceeded("Invocation deadline exceeded"));
        }
        forwarded.set_timeout(remaining);
        // No retries: an error after dispatch does not imply non-execution.
        let result = tokio::time::timeout(remaining, client.invoke(forwarded))
            .await
            .map_err(|_| Status::deadline_exceeded("Invocation deadline exceeded"))?;
        drop(reservation);
        result.map_err(|error| {
            let mut source = std::error::Error::source(&error);
            while let Some(cause) = source {
                if cause.is::<tonic::TimeoutExpired>() {
                    return Status::deadline_exceeded("Invocation deadline exceeded");
                }
                source = cause.source();
            }
            error
        })
    }
}

#[tonic::async_trait]
impl SchedulerService for Service {
    async fn register_worker(
        &self,
        request: Request<RegisterWorkerRequest>,
    ) -> Result<Response<RegisterWorkerResponse>, Status> {
        let worker = request.into_inner();
        let endpoint = Endpoint::from_shared(worker.endpoint.clone())
            .map_err(|_| Status::invalid_argument("Invalid worker endpoint"))?
            .connect_timeout(Duration::from_secs(3));
        // Lazy channels are reusable and never hold the registry lock during I/O.
        let connection = WorkerServiceClient::new(endpoint.connect_lazy())
            // Do not impose tonic's default cap over the selected Worker's policy.
            .max_decoding_message_size(usize::MAX)
            .max_encoding_message_size(usize::MAX);
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Status::internal("Unable to create registration"))?
            .as_nanos();
        let session = format!(
            "{}-{epoch}-{}",
            std::process::id(),
            SESSIONS.fetch_add(1, Ordering::Relaxed)
        );
        self.registry
            .register(Worker {
                id: worker.worker_id.clone(),
                session: session.clone(),
                endpoint: worker.endpoint.clone(),
                runtimes: worker.runtimes,
                maximum: worker.max_concurrency,
                available: worker.available_capacity,
                connection,
            })
            .map_err(crate::error::status)?;
        Ok(Response::new(RegisterWorkerResponse {
            registration_id: session,
            heartbeat_timeout_seconds: self.heartbeat_timeout.as_secs(),
        }))
    }
    async fn heartbeat(
        &self,
        request: Request<HeartbeatRequest>,
    ) -> Result<Response<HeartbeatResponse>, Status> {
        let request = request.into_inner();
        self.registry
            .heartbeat(
                &request.worker_id,
                &request.registration_id,
                request.available_capacity,
            )
            .map_err(crate::error::status)?;
        Ok(Response::new(HeartbeatResponse {}))
    }
    async fn unregister_worker(
        &self,
        request: Request<UnregisterWorkerRequest>,
    ) -> Result<Response<UnregisterWorkerResponse>, Status> {
        let request = request.into_inner();
        self.registry
            .unregister(&request.worker_id, &request.registration_id)
            .map_err(crate::error::status)?;
        Ok(Response::new(UnregisterWorkerResponse {}))
    }
    async fn invoke(
        &self,
        request: Request<InvokeRequest>,
    ) -> Result<Response<InvokeResponse>, Status> {
        let invocation_id = request
            .get_ref()
            .invocation
            .as_ref()
            .and_then(|invocation| invocation.context.as_ref())
            .map(|context| context.invocation_id.as_str())
            .filter(|id| validate_id(id))
            .ok_or_else(|| Status::invalid_argument("Missing or invalid invocation ID"))?
            .to_owned();
        scope(invocation_id, async {
            let span = tracing::info_span!(
                "scheduler_invoke",
                artifact_digest = tracing::field::Empty,
                worker_id = tracing::field::Empty,
            );
            async {
                let mut operation = Operation::new("scheduler_invoke");
                let result = self.invoke_inner(request).await;
                match &result {
                    Ok(response) => {
                        use noctiforge_protocol::invocation::invoke_response::Result;
                        let outcome = match response.get_ref().result {
                            Some(Result::Output(_)) => "success",
                            Some(Result::Problem(_)) => "function_problem",
                            None => "missing_result",
                        };
                        operation.finish(outcome);
                    }
                    Err(error) => {
                        tracing::warn!(
                            event = "scheduler_invocation_failed",
                            status_code = ?error.code(),
                            "Scheduler invocation failed"
                        );
                        operation.finish("failure");
                    }
                }
                result
            }
            .instrument(span)
            .await
        })
        .await
    }
}
