#![allow(clippy::panic_in_result_fn)]
use crate::service::{Service, Workers};
use noctiforge_protocol::{
    invocation::{self, invoke_response::Result as Output},
    scheduler::{
        scheduler_service_client::SchedulerServiceClient,
        scheduler_service_server::{SchedulerService, SchedulerServiceServer},
        *,
    },
    worker::{
        self,
        worker_service_server::{WorkerService, WorkerServiceServer},
    },
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

#[derive(Clone, Default)]
struct LogCapture(Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for LogCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl LogCapture {
    fn text(&self) -> String {
        String::from_utf8_lossy(
            &self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_owned()
    }
}

fn assert_correlated_record(line: &str) {
    assert!(
        line.contains("\"invocation_id\":\"9c36d7d0-1631-4f2a-8ac8-d97b6dc1887f\""),
        "{line}"
    );
    assert!(
        line.contains(&format!(
            "\"artifact_digest\":\"{}\"",
            artifact_core::Digest::new(b"test")
        )),
        "{line}"
    );
    assert!(line.contains("\"worker_id\":"), "{line}");
    assert!(line.contains("\"component\":\"scheduler\""), "{line}");
    assert!(line.contains("\"log_kind\":\"system\""), "{line}");
}

struct Echo(Arc<AtomicUsize>);
#[tonic::async_trait]
impl WorkerService for Echo {
    async fn invoke(
        &self,
        request: Request<worker::InvokeRequest>,
    ) -> Result<Response<invocation::InvokeResponse>, Status> {
        self.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            request
                .metadata()
                .get("x-test")
                .and_then(|v| v.to_str().ok()),
            Some("preserved")
        );
        let request = request.into_inner();
        assert_eq!(
            request.digest,
            artifact_core::Digest::new(b"test").to_string()
        );
        let invocation = request
            .invocation
            .ok_or_else(|| Status::invalid_argument("missing"))?;
        assert_eq!(invocation.context, Some(context()));
        let payload = invocation.payload;
        if payload == b"fail" {
            return Err(Status::failed_precondition("worker error"));
        }
        if payload == b"resource" {
            return Err(Status::resource_exhausted(
                "RESOURCE_EXHAUSTED: handler fuel limit exceeded",
            ));
        }
        if payload == b"deadline" {
            return Err(Status::deadline_exceeded(
                "DEADLINE_EXCEEDED: handler timed out",
            ));
        }
        if payload == b"slow" {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        let result = if payload == b"problem" {
            Output::Problem(invocation::Problem {
                r#type: "function".into(),
                details: "unchanged".into(),
            })
        } else {
            Output::Output(payload)
        };
        Ok(Response::new(invocation::InvokeResponse {
            result: Some(result),
        }))
    }
}
fn context() -> invocation::Context {
    invocation::Context {
        invocation_id: "9c36d7d0-1631-4f2a-8ac8-d97b6dc1887f".into(),
        values: [("key".into(), "value".into())].into(),
    }
}
fn invoke(payload: &[u8]) -> Request<InvokeRequest> {
    let mut request = Request::new(InvokeRequest {
        digest: artifact_core::Digest::new(b"test").to_string(),
        invocation: Some(invocation::InvokeRequest {
            payload: payload.to_vec(),
            context: Some(context()),
        }),
    });
    request.metadata_mut().insert(
        "x-test",
        tonic::metadata::MetadataValue::from_static("preserved"),
    );
    request
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "Keep dispatch counts, capacity checks, and correlated logs in one stateful two-worker lifecycle"
)]
async fn two_worker_cluster_forwarding_fairness_errors_and_no_retries() -> color_eyre::Result<()> {
    let capture = LogCapture::default();
    let _subscriber = tracing::subscriber::set_default(noctiforge_observability::subscriber(
        "scheduler",
        capture.clone(),
    ));
    let registry = Workers::new(Duration::from_secs(15));
    let mut tasks = Vec::new();
    let mut counts = Vec::new();
    let service = Service {
        registry: Arc::clone(&registry),
        heartbeat_timeout: Duration::from_secs(15),
        invocation_timeout: Duration::from_millis(100),
    };
    for id in ["a", "b"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let count = Arc::new(AtomicUsize::new(0));
        counts.push(Arc::clone(&count));
        tasks.push(tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(WorkerServiceServer::new(Echo(count)))
                .serve_with_incoming(TcpListenerStream::new(listener))
                .await
        }));
        service
            .register_worker(Request::new(RegisterWorkerRequest {
                worker_id: id.into(),
                endpoint,
                runtimes: vec!["wasm".into()],
                max_concurrency: 1,
                available_capacity: 1,
            }))
            .await?;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    tasks.push(tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(SchedulerServiceServer::new(service))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
    }));
    let mut client = SchedulerServiceClient::connect(endpoint).await?;
    for invocation_id in ["", "not-a-uuid", "9c36d7d016314f2a8ac8d97b6dc1887f"] {
        let mut request = invoke(b"must-not-dispatch");
        if let Some(context) = request
            .get_mut()
            .invocation
            .as_mut()
            .and_then(|i| i.context.as_mut())
        {
            context.invocation_id = invocation_id.into();
        }
        assert_eq!(
            client.invoke(request).await.err().map(|e| e.code()),
            Some(tonic::Code::InvalidArgument)
        );
    }
    let mut missing_context = invoke(b"must-not-dispatch");
    if let Some(invocation) = missing_context.get_mut().invocation.as_mut() {
        invocation.context = None;
    }
    assert_eq!(
        client.invoke(missing_context).await.err().map(|e| e.code()),
        Some(tonic::Code::InvalidArgument)
    );
    let mut missing_invocation = invoke(b"must-not-dispatch");
    missing_invocation.get_mut().invocation = None;
    assert_eq!(
        client
            .invoke(missing_invocation)
            .await
            .err()
            .map(|e| e.code()),
        Some(tonic::Code::InvalidArgument)
    );
    assert!(counts.iter().all(|count| count.load(Ordering::SeqCst) == 0));
    for _ in 0..4 {
        assert_eq!(
            client.invoke(invoke(b"echo")).await?.into_inner().result,
            Some(Output::Output(b"echo".to_vec()))
        );
    }
    assert!(counts.iter().all(|count| count.load(Ordering::SeqCst) == 2));
    assert_eq!(
        client.invoke(invoke(b"problem")).await?.into_inner().result,
        Some(Output::Problem(invocation::Problem {
            r#type: "function".into(),
            details: "unchanged".into()
        }))
    );
    let before: usize = counts.iter().map(|c| c.load(Ordering::SeqCst)).sum();
    assert_eq!(
        client.invoke(invoke(b"fail")).await.err().map(|e| e.code()),
        Some(tonic::Code::FailedPrecondition)
    );
    let after: usize = counts.iter().map(|c| c.load(Ordering::SeqCst)).sum();
    assert_eq!(after.saturating_sub(before), 1);
    for (payload, code) in [
        (b"resource".as_slice(), tonic::Code::ResourceExhausted),
        (b"deadline".as_slice(), tonic::Code::DeadlineExceeded),
    ] {
        let before: usize = counts.iter().map(|c| c.load(Ordering::SeqCst)).sum();
        assert_eq!(
            client.invoke(invoke(payload)).await.err().map(|e| e.code()),
            Some(code)
        );
        let after: usize = counts.iter().map(|c| c.load(Ordering::SeqCst)).sum();
        assert_eq!(
            after.saturating_sub(before),
            1,
            "resource failures must not authorize redispatch"
        );
    }
    assert_eq!(
        client.invoke(invoke(b"slow")).await.err().map(|e| e.code()),
        Some(tonic::Code::DeadlineExceeded)
    );
    let first = registry.reserve(None)?;
    let second = registry.reserve(None)?;
    assert!(matches!(
        registry.reserve(None),
        Err(scheduler::Error::Exhausted)
    ));
    drop((first, second));
    for task in tasks {
        task.abort();
        let _ = task.await;
    }
    let logs = capture.text();
    for outcome in ["success", "function_problem", "failure"] {
        let records: Vec<_> = logs
            .lines()
            .filter(|line| line.contains(&format!("\"outcome\":\"{outcome}\"")))
            .collect();
        assert!(!records.is_empty(), "{logs}");
        for record in records {
            assert_correlated_record(record);
            assert!(record.contains("\"duration_ms\":"));
        }
    }
    assert!(logs.contains("\"event\":\"worker_selected\""));
    assert!(logs.contains("\"status_code\":\"FailedPrecondition\""));
    for secret in [
        "worker error",
        "unchanged",
        "handler fuel limit exceeded",
        "handler timed out",
        "must-not-dispatch",
        "127.0.0.1",
        "\"key\"",
        "\"value\"",
    ] {
        assert!(!logs.contains(secret), "{logs}");
    }
    Ok(())
}

#[tokio::test]
async fn cancellation_releases_reservation_and_invalid_requests_do_not_reserve()
-> color_eyre::Result<()> {
    let capture = LogCapture::default();
    let _subscriber = tracing::subscriber::set_default(noctiforge_observability::subscriber(
        "scheduler",
        capture.clone(),
    ));
    let registry = Workers::new(Duration::from_secs(15));
    let service = Service {
        registry: Arc::clone(&registry),
        heartbeat_timeout: Duration::from_secs(15),
        invocation_timeout: Duration::from_secs(30),
    };
    // A listening socket without an HTTP/2 responder keeps dispatch pending.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    service
        .register_worker(Request::new(RegisterWorkerRequest {
            worker_id: "a".into(),
            endpoint: format!("http://{}", listener.local_addr()?),
            runtimes: vec!["wasm".into()],
            max_concurrency: 1,
            available_capacity: 1,
        }))
        .await?;
    let mut invalid = invoke(b"test");
    invalid.get_mut().digest = "bad".into();
    assert_eq!(
        service.invoke(invalid).await.err().map(|e| e.code()),
        Some(tonic::Code::InvalidArgument)
    );
    let occupied = registry.reserve(None)?;
    let mut missing_id = invoke(b"must-not-dispatch");
    if let Some(context) = missing_id
        .get_mut()
        .invocation
        .as_mut()
        .and_then(|i| i.context.as_mut())
    {
        context.invocation_id.clear();
    }
    assert_eq!(
        service.invoke(missing_id).await.err().map(|e| e.code()),
        Some(tonic::Code::InvalidArgument)
    );
    drop(occupied);
    // Poll once, then cancel while connection/response is pending.
    {
        let future = service.invoke(invoke(b"slow"));
        tokio::pin!(future);
        tokio::select! { biased; _ = &mut future => {}, () = tokio::task::yield_now() => {} }
        assert!(matches!(
            registry.reserve(None),
            Err(scheduler::Error::Exhausted)
        ));
    }
    assert!(registry.reserve(None).is_ok());
    let logs = capture.text();
    let abandoned: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("\"outcome\":\"observation_abandoned\""))
        .collect();
    assert_eq!(abandoned.len(), 1, "{logs}");
    for record in abandoned {
        assert_correlated_record(record);
        assert!(record.contains("\"duration_ms\":"));
    }
    let mut deadline = invoke(b"slow");
    deadline.set_timeout(Duration::from_millis(10));
    assert_eq!(
        service.invoke(deadline).await.err().map(|e| e.code()),
        Some(tonic::Code::DeadlineExceeded)
    );
    assert!(registry.reserve(None).is_ok());
    Ok(())
}

#[tokio::test]
async fn worker_lifecycle_logs_exclude_endpoints_and_session_secrets() -> color_eyre::Result<()> {
    let capture = LogCapture::default();
    let _subscriber = tracing::subscriber::set_default(noctiforge_observability::subscriber(
        "scheduler",
        capture.clone(),
    ));
    let registration = || scheduler::Worker {
        id: "worker-1".into(),
        session: "session-secret".into(),
        endpoint: "http://user:password@host".into(),
        runtimes: vec!["wasm".into()],
        maximum: 1,
        available: 1,
        connection: (),
    };
    let registry = scheduler::Registry::new(Duration::ZERO);
    registry.register(registration())?;
    registry.expire();
    let registry = scheduler::Registry::new(Duration::from_secs(60));
    registry.register(registration())?;
    registry.unregister("worker-1", "session-secret")?;
    let mut invalid = registration();
    invalid.id = "unsafe-credential:password".into();
    assert_eq!(registry.register(invalid), Err(scheduler::Error::Invalid));
    let logs = capture.text();
    for event in ["worker_registered", "worker_expired", "worker_unregistered"] {
        assert!(logs.contains(&format!("\"event\":\"{event}\"")), "{logs}");
    }
    assert!(
        logs.lines()
            .all(|line| line.contains("\"worker_id\":\"worker-1\""))
    );
    for secret in ["password", "http://", "session-secret", "unsafe-credential"] {
        assert!(!logs.contains(secret), "{logs}");
    }
    Ok(())
}
