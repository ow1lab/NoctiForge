#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use artifact_core::{
    Digest,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use noctiforge_protocol::{
    invocation::{
        InvokeRequest as Invocation, InvokeResponse, Problem,
        invoke_response::Result as InvocationResult,
    },
    worker::{InvokeRequest, worker_service_client::WorkerServiceClient},
};
use prost::Message;
use std::fmt::Write;
use tokio::sync::oneshot;

pub fn worker(repository: Arc<dyn ArtifactRepository>, concurrency: usize) -> Arc<Worker> {
    let mut registry = RuntimeRegistry::default();
    registry.register(RuntimeKind::Wasm, WasmEngine::default());
    Arc::new(Worker::new(
        InstancePool::new(
            Arc::new(registry),
            worker::config::PoolConfig {
                concurrency,
                ..Default::default()
            },
        ),
        repository,
    ))
}

pub async fn artifact(repository: &dyn ArtifactRepository, result: InvocationResult) -> Digest {
    let response = InvokeResponse {
        result: Some(result),
    }
    .encode_to_vec();
    let mut bytes = String::new();
    for byte in &response {
        write!(bytes, "\\{byte:02x}").unwrap();
    }
    let length = response.len();
    let module = wat::parse_str(format!(
        r#"(module
        (memory (export "memory") 1)
        (data (i32.const 8) "{bytes}")
        (func (export "alloc") (param i32) (result i32) i32.const 1024)
        (func (export "dealloc") (param i32 i32))
        (func (export "run") (param i32 i32) (result i64)
            i64.const 8 i64.const 32 i64.shl i64.const {length} i64.or)
    )"#
    ))
    .unwrap();
    let (digest, size) = repository.put_blob(module.into()).await.unwrap();
    repository
        .put_manifest(ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest,
                size,
                media_type: "application/wasm".into(),
            },
            runtime: RuntimeSpec::Wasm,
            resources: None,
        })
        .await
        .unwrap()
}

pub fn invocation() -> Invocation {
    Invocation {
        context: Some(runtime_core::Context {
            invocation_id: noctiforge_observability::new_id(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn request(digest: Digest) -> InvokeRequest {
    InvokeRequest {
        digest: digest.to_string(),
        invocation: Some(invocation()),
    }
}

async fn start(
    worker: Arc<Worker>,
) -> (
    WorkerServiceClient<tonic::transport::Channel>,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        serve(
            listener,
            worker,
            Duration::from_secs(30),
            Duration::from_secs(2),
            async {
                let _ = stopped.await;
            },
        )
        .await
        .unwrap();
    });
    let client = WorkerServiceClient::connect(endpoint).await.unwrap();
    (client, stop, task)
}

#[test]
fn configuration_rejects_zero_capacity_and_timer_intervals() {
    for flag in [
        "--max-concurrency",
        "--cleanup-interval-seconds",
        "--shutdown-timeout-seconds",
    ] {
        assert!(config::Config::try_parse_from(["worker", flag, "0"]).is_err());
    }
}

#[test]
fn operator_yaml_policy_is_strict_and_uses_independent_defaults() {
    let config =
        config::Config::try_parse_from(["worker", "--resource-policy", "worker.yaml"]).unwrap();
    assert_eq!(
        config.resource_policy.as_deref(),
        Some(std::path::Path::new("worker.yaml"))
    );
    let policy = worker::WorkerPolicy::from_yaml("defaults:\n  handler_fuel: 20000000\nceilings:\n  handler_timeout_ms: 60000\nrequest_bytes: 4096\n").unwrap();
    assert_eq!(policy.defaults.handler_fuel, 20_000_000);
    assert_eq!(policy.ceilings.handler_fuel, 100_000_000);
    assert_eq!(policy.defaults.handler_timeout, Duration::from_secs(30));
    assert_eq!(policy.ceilings.handler_timeout, Duration::from_secs(60));
    assert_eq!(policy.defaults.request_bytes, 4096);
    for source in [
        "defaults:\n  handler_fuel: 0\n",
        "defaults:\n  handler_fuel: null\n",
        "defaults:\n  memory_bytes: -1\n",
        "defaults:\n  handler_fuel: 18446744073709551616\n",
        "defaults:\n  handler_fuel: 100000001\n",
        "preparation_concurrency: 0\n",
        "startup_timeout_ms: 0\n",
        "defaults:\n  unexpected: 1\n",
        "unexpected: 1\n",
        "request_bytes: '4096'\n",
        "defaults: null\n",
    ] {
        assert!(worker::WorkerPolicy::from_yaml(source).is_err(), "{source}");
    }
}

#[test]
fn error_mapping_is_typed_and_sanitized() {
    use artifact_core::ArtifactError;
    use runtime_core::RuntimeError;
    use worker::error::WorkerError;
    for (error, expected) in [
        (
            WorkerError::Runtime(RuntimeError::Unsupported(RuntimeKind::Wasm)),
            tonic::Code::FailedPrecondition,
        ),
        (
            WorkerError::Artifact(ArtifactError::Remote("secret remote URL".into())),
            tonic::Code::Unavailable,
        ),
        (
            WorkerError::Runtime(RuntimeError::Execution("secret guest diagnostics".into())),
            tonic::Code::Internal,
        ),
        (
            WorkerError::Runtime(RuntimeError::ResourceExhausted("handler fuel")),
            tonic::Code::ResourceExhausted,
        ),
        (
            WorkerError::Runtime(RuntimeError::Timeout("allocation")),
            tonic::Code::DeadlineExceeded,
        ),
        (
            WorkerError::Runtime(RuntimeError::Policy(
                "secret internal policy details".into(),
            )),
            tonic::Code::FailedPrecondition,
        ),
        (
            WorkerError::Runtime(RuntimeError::InvalidPolicy(
                "secret malformed policy details".into(),
            )),
            tonic::Code::InvalidArgument,
        ),
        (
            WorkerError::Artifact(ArtifactError::InvalidResources("invalid field")),
            tonic::Code::InvalidArgument,
        ),
        (
            WorkerError::Artifact(ArtifactError::ResourceExhausted("manifest")),
            tonic::Code::ResourceExhausted,
        ),
        (
            WorkerError::Artifact(ArtifactError::Timeout),
            tonic::Code::DeadlineExceeded,
        ),
        (WorkerError::ShuttingDown, tonic::Code::Unavailable),
    ] {
        let status = error::status(&error);
        assert_eq!(status.code(), expected);
        assert!(!status.message().contains("secret"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_wasm_validation_problems_and_concurrent_requests() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(FilesystemRepository::new(root.path().into()).await.unwrap());
    let digest = artifact(
        repository.as_ref(),
        InvocationResult::Output(b"ok".to_vec()),
    )
    .await;
    let problem = Problem {
        r#type: "example/problem".into(),
        details: "expected".into(),
    };
    let problem_digest = artifact(
        repository.as_ref(),
        InvocationResult::Problem(problem.clone()),
    )
    .await;
    let (mut client, stop, task) = start(worker(repository, 2)).await;
    for (request, code) in [
        (
            InvokeRequest {
                digest: "invalid".into(),
                invocation: Some(Invocation::default()),
            },
            tonic::Code::InvalidArgument,
        ),
        (
            InvokeRequest {
                digest: digest.to_string(),
                invocation: None,
            },
            tonic::Code::InvalidArgument,
        ),
        (request(Digest::new(b"missing")), tonic::Code::NotFound),
    ] {
        assert_eq!(client.invoke(request).await.unwrap_err().code(), code);
    }
    assert_eq!(
        client
            .invoke(request(problem_digest))
            .await
            .unwrap()
            .into_inner()
            .result,
        Some(InvocationResult::Problem(problem))
    );
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let mut client = client.clone();
        tasks.spawn(async move {
            assert_eq!(
                client
                    .invoke(request(digest))
                    .await
                    .unwrap()
                    .into_inner()
                    .result,
                Some(InvocationResult::Output(b"ok".to_vec()))
            );
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert!(client.invoke(request(digest)).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grpc_enforces_shared_policy_and_recovers_after_resource_failures() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(FilesystemRepository::new(root.path().into()).await.unwrap());
    let valid = artifact(
        repository.as_ref(),
        InvocationResult::Output(b"ok".to_vec()),
    )
    .await;
    let large = artifact(repository.as_ref(), InvocationResult::Output(vec![0; 128])).await;
    let problem = artifact(
        repository.as_ref(),
        InvocationResult::Problem(Problem {
            r#type: "example/problem".into(),
            details: "x".repeat(128),
        }),
    )
    .await;
    let mut incompatible = repository.get_manifest(&valid).await.unwrap();
    incompatible.resources = Some(artifact_core::manifest::ArtifactResources {
        memory_bytes: Some(512 * 1024 * 1024),
        ..Default::default()
    });
    let incompatible = repository.put_manifest(incompatible).await.unwrap();
    let mut policy = worker::WorkerPolicy::default();
    policy.defaults.response_bytes = 32;
    policy.defaults.request_bytes = invocation().encoded_len();
    let mut registry = RuntimeRegistry::default();
    registry.register(RuntimeKind::Wasm, WasmEngine::default());
    let worker = Arc::new(
        Worker::with_policy(
            InstancePool::new(Arc::new(registry), worker::config::PoolConfig::default()),
            repository,
            policy,
        )
        .unwrap(),
    );
    let (mut client, stop, task) = start(worker).await;
    for (digest, expected) in [
        (large, tonic::Code::ResourceExhausted),
        (problem, tonic::Code::ResourceExhausted),
        (incompatible, tonic::Code::FailedPrecondition),
    ] {
        let error = client.invoke(request(digest)).await.unwrap_err();
        assert_eq!(error.code(), expected);
        assert!(!error.message().contains("x".repeat(128).as_str()));
        assert!(client.invoke(request(valid)).await.is_ok());
    }
    // The small excess reaches the shared Worker check; the larger envelope
    // exceeds tonic's pre-decode bound and must expose the same public category.
    for context_bytes in [64, 1024] {
        let mut oversized = request(valid);
        oversized.invocation.as_mut().unwrap().context = Some(runtime_core::Context {
            invocation_id: noctiforge_observability::new_id(),
            values: [("oversized".into(), "x".repeat(context_bytes))].into(),
        });
        let error = client.invoke(oversized).await.unwrap_err();
        assert_eq!(
            error.code(),
            tonic::Code::ResourceExhausted,
            "{context_bytes}: {error}"
        );
        assert_eq!(
            error.message(),
            "RESOURCE_EXHAUSTED: request limit exceeded"
        );
        assert!(client.invoke(request(valid)).await.is_ok());
    }
    stop.send(()).unwrap();
    task.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_resolution_then_offline_cache() {
    use artifact::{Artifact, artifact::artifact_service_server::ArtifactServiceServer};
    let root = tempfile::tempdir().unwrap();
    let remote = Arc::new(
        FilesystemRepository::new(root.path().join("remote"))
            .await
            .unwrap(),
    );
    let digest = artifact(
        remote.as_ref(),
        InvocationResult::Output(b"remote".to_vec()),
    )
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (stop_remote, stopped) = oneshot::channel();
    let remote_task = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(ArtifactServiceServer::new(Artifact::new(remote)))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    let local = Arc::new(
        FilesystemRepository::new(root.path().join("cache"))
            .await
            .unwrap(),
    );
    let resolver = Arc::new(ArtifactResolver::new(
        local,
        Some(Arc::new(RemoteRepository::new(endpoint))),
    ));
    let (mut client, stop, task) = start(worker(resolver, 2)).await;
    assert!(client.invoke(request(digest)).await.is_ok());
    stop_remote.send(()).unwrap();
    remote_task.await.unwrap();
    assert_eq!(
        client
            .invoke(request(digest))
            .await
            .unwrap()
            .into_inner()
            .result,
        Some(InvocationResult::Output(b"remote".to_vec()))
    );
    assert_eq!(
        client
            .invoke(request(Digest::new(b"uncached")))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::Unavailable
    );
    stop.send(()).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn bounded_shutdown_cancels_nonterminating_wasm() {
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(FilesystemRepository::new(root.path().into()).await.unwrap());
    let wasm = wat::parse_str(
        r#"(module
        (memory (export "memory") 1)
        (func (export "alloc") (param i32) (result i32) i32.const 1024)
        (func (export "dealloc") (param i32 i32))
        (func (export "run") (param i32 i32) (result i64)
            (loop $forever br $forever) i64.const 0))"#,
    )
    .unwrap();
    let (digest, size) = repository.put_blob(wasm.into()).await.unwrap();
    let digest = repository
        .put_manifest(ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest,
                size,
                media_type: "application/wasm".into(),
            },
            runtime: RuntimeSpec::Wasm,
            resources: None,
        })
        .await
        .unwrap();
    let worker = worker(repository, 1);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        serve(
            listener,
            worker,
            Duration::from_secs(30),
            Duration::from_millis(100),
            async {
                let _ = stopped.await;
            },
        )
        .await
        .unwrap();
    });
    let mut client = WorkerServiceClient::connect(endpoint).await.unwrap();
    let invocation = tokio::spawn(async move { client.invoke(request(digest)).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), invocation)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
}

#[derive(Default)]
struct Counts {
    starts: std::sync::atomic::AtomicUsize,
    active: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
    stops: std::sync::atomic::AtomicUsize,
}
struct CountingRuntime(Arc<Counts>);
struct CountingInstance(Arc<Counts>);
struct ActiveInvocation<'a>(&'a Counts);

impl Drop for ActiveInvocation<'_> {
    fn drop(&mut self) {
        self.0
            .active
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl runtime_core::Runtime for CountingRuntime {
    async fn start(
        &self,
        _: runtime_core::RuntimeConfig,
    ) -> Result<Box<dyn runtime_core::Instance>, runtime_core::RuntimeError> {
        self.0
            .starts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Box::new(CountingInstance(Arc::clone(&self.0))))
    }
}

#[async_trait::async_trait]
impl runtime_core::Instance for CountingInstance {
    async fn invoke(
        &mut self,
        _: Invocation,
    ) -> Result<InvokeResponse, runtime_core::RuntimeError> {
        use std::sync::atomic::Ordering::SeqCst;
        self.0.active.fetch_add(1, SeqCst);
        let active = ActiveInvocation(&self.0);
        self.0.peak.fetch_max(self.0.active.load(SeqCst), SeqCst);
        tokio::time::sleep(Duration::from_millis(25)).await;
        drop(active);
        Ok(InvokeResponse {
            result: Some(InvocationResult::Output(Vec::new())),
        })
    }
    async fn stop(self: Box<Self>) -> Result<(), runtime_core::RuntimeError> {
        self.0
            .stops
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn shared_pool_limits_reuses_and_drains() {
    use std::sync::atomic::Ordering::SeqCst;
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(FilesystemRepository::new(root.path().into()).await.unwrap());
    let digest = artifact(repository.as_ref(), InvocationResult::Output(Vec::new())).await;
    let counts = Arc::new(Counts::default());
    let mut registry = RuntimeRegistry::default();
    registry.register(RuntimeKind::Wasm, CountingRuntime(Arc::clone(&counts)));
    let worker = Arc::new(Worker::new(
        InstancePool::new(
            Arc::new(registry),
            worker::config::PoolConfig {
                concurrency: 2,
                ..Default::default()
            },
        ),
        repository,
    ));
    let (client, stop, task) = start(worker).await;
    let mut requests = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let mut client = client.clone();
        requests.spawn(async move {
            client.invoke(request(digest)).await.unwrap();
        });
    }
    while let Some(result) = requests.join_next().await {
        result.unwrap();
    }
    assert_eq!(counts.starts.load(SeqCst), 2);
    assert_eq!(counts.peak.load(SeqCst), 2);
    let mut client = client;
    let invocation = tokio::spawn(async move {
        client.invoke(request(digest)).await.unwrap();
    });
    while counts.active.load(SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    stop.send(()).unwrap();
    task.await.unwrap();
    invocation.await.unwrap();
    assert_eq!(counts.active.load(SeqCst), 0);
    assert_eq!(counts.stops.load(SeqCst), 2);
}

#[tokio::test]
async fn cancelled_core_invocation_stops_instance_and_releases_capacity() {
    use std::sync::atomic::Ordering::SeqCst;
    let root = tempfile::tempdir().unwrap();
    let repository = Arc::new(FilesystemRepository::new(root.path().into()).await.unwrap());
    let digest = artifact(repository.as_ref(), InvocationResult::Output(Vec::new())).await;
    let counts = Arc::new(Counts::default());
    let mut registry = RuntimeRegistry::default();
    registry.register(RuntimeKind::Wasm, CountingRuntime(Arc::clone(&counts)));
    let worker = Arc::new(Worker::new(
        InstancePool::new(
            Arc::new(registry),
            worker::config::PoolConfig {
                concurrency: 1,
                ..Default::default()
            },
        ),
        repository,
    ));
    let shared = Arc::clone(&worker);
    let invocation_task = tokio::spawn(async move { shared.invoke(digest, invocation()).await });
    while counts.active.load(SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    invocation_task.abort();
    assert!(invocation_task.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(1), async {
        while counts.stops.load(SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(1), worker.invoke(digest, invocation()))
        .await
        .unwrap()
        .unwrap();
    worker.shutdown().await;
    assert_eq!(counts.starts.load(SeqCst), 2);
    assert_eq!(counts.stops.load(SeqCst), 2);
    assert_eq!(counts.peak.load(SeqCst), 1);
    assert_eq!(counts.active.load(SeqCst), 0);
    assert!(matches!(
        worker.invoke(digest, invocation()).await,
        Err(worker::error::WorkerError::ShuttingDown)
    ));
}

#[path = "observability_tests.rs"]
mod observability;
