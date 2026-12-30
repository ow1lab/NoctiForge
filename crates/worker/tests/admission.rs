#![allow(clippy::all, clippy::pedantic, clippy::nursery, clippy::unwrap_used)]
use artifact_core::{
    ArtifactError, ArtifactPublication, ArtifactReadLimits, ArtifactRepository, Digest,
    manifest::{ArtifactManifest, Descriptor, RuntimeSpec},
};
use async_trait::async_trait;
use bytes::Bytes;
use runtime_core::{
    Instance, InvokeRequest, InvokeResponse, Runtime, RuntimeConfig, RuntimeError, RuntimeKind,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Semaphore, mpsc};
use worker::{
    Worker, WorkerPolicy, config::PoolConfig, error::WorkerError, pool::InstancePool,
    registry::RuntimeRegistry,
};

// A controlled repository boundary, not a mock of Worker internals. Transient
// failures use exactly the typed failures produced by the remote adapter.
struct Repository {
    calls: AtomicUsize,
    failures: usize,
    permanent: bool,
    entered: mpsc::UnboundedSender<()>,
    gate: Option<Arc<Semaphore>>,
}
#[async_trait]
impl ArtifactRepository for Repository {
    async fn publish(&self, _: ArtifactPublication) -> Result<Digest, ArtifactError> {
        Err(ArtifactError::UnsupportedOperation("test publication"))
    }
    async fn put_blob(&self, _: Bytes) -> Result<(Digest, u64), ArtifactError> {
        Err(ArtifactError::UnsupportedOperation("test cache"))
    }
    async fn exist_blob(&self, _: &Digest) -> Result<bool, ArtifactError> {
        Ok(true)
    }
    async fn put_manifest(&self, _: ArtifactManifest) -> Result<Digest, ArtifactError> {
        Err(ArtifactError::UnsupportedOperation("test cache"))
    }
    async fn get_blob(&self, _: &Digest) -> Result<Bytes, ArtifactError> {
        Ok(Bytes::from_static(b"module"))
    }
    async fn get_manifest(&self, _: &Digest) -> Result<ArtifactManifest, ArtifactError> {
        Ok(ArtifactManifest {
            schema_version: 1,
            main: Descriptor {
                digest: Digest::new(b"module"),
                size: 6,
                media_type: "application/wasm".into(),
            },
            runtime: RuntimeSpec::Wasm,
            resources: None,
        })
    }
    async fn get_blob_bounded(&self, digest: &Digest, _: usize) -> Result<Bytes, ArtifactError> {
        self.get_blob(digest).await
    }
    async fn get_manifest_bounded(
        &self,
        digest: &Digest,
        _: ArtifactReadLimits,
    ) -> Result<ArtifactManifest, ArtifactError> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.send(()).unwrap();
        if self.permanent {
            return Err(ArtifactError::NotFound(*digest));
        }
        if count < self.failures {
            return Err(ArtifactError::Unavailable("temporary test outage".into()));
        }
        if let Some(gate) = &self.gate {
            gate.acquire().await.unwrap().forget();
        }
        self.get_manifest(digest).await
    }
}
struct ControlledStartup {
    entered: mpsc::UnboundedSender<()>,
    finish: Arc<Semaphore>,
    stops: Arc<AtomicUsize>,
}
struct StoppedInstance(Arc<AtomicUsize>);
#[async_trait]
impl Instance for StoppedInstance {
    async fn invoke(&mut self, _: InvokeRequest) -> Result<InvokeResponse, RuntimeError> {
        Ok(InvokeResponse {
            result: Some(noctiforge_protocol::invocation::invoke_response::Result::Output(vec![])),
        })
    }
    async fn stop(self: Box<Self>) -> Result<(), RuntimeError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
#[async_trait]
impl Runtime for ControlledStartup {
    async fn start(&self, _: RuntimeConfig) -> Result<Box<dyn Instance>, RuntimeError> {
        self.entered.send(()).unwrap();
        self.finish.acquire().await.unwrap().forget();
        Ok(Box::new(StoppedInstance(self.stops.clone())))
    }
}

#[tokio::test]
async fn cancelled_startup_retains_execution_and_startup_until_real_completion() {
    let (manifest_send, _manifest_recv) = mpsc::unbounded_channel();
    let repo = Arc::new(Repository {
        calls: AtomicUsize::new(0),
        failures: 0,
        permanent: false,
        entered: manifest_send,
        gate: None,
    });
    let (entered, mut events) = mpsc::unbounded_channel();
    let finish = Arc::new(Semaphore::new(0));
    let stops = Arc::new(AtomicUsize::new(0));
    let mut registry = RuntimeRegistry::default();
    registry.register(
        RuntimeKind::Wasm,
        ControlledStartup {
            entered,
            finish: finish.clone(),
            stops: stops.clone(),
        },
    );
    let mut policy = WorkerPolicy::default();
    policy.startup_concurrency = 1;
    let pool = InstancePool::new(
        Arc::new(registry),
        PoolConfig {
            concurrency: 2,
            max_idle_instances: 0,
            ..Default::default()
        },
    );
    let worker = Arc::new(Worker::with_policy(pool, repo, policy).unwrap());
    let first = tokio::spawn({
        let worker = worker.clone();
        async move { worker.invoke(Digest::new(b"a"), request()).await }
    });
    events.recv().await.unwrap();
    first.abort();
    let _ = first.await;
    assert_eq!(
        worker.available_capacity(),
        1,
        "cancel cannot release a still-running startup"
    );
    let second = tokio::spawn({
        let worker = worker.clone();
        async move { worker.invoke(Digest::new(b"b"), request()).await }
    });
    tokio::task::yield_now().await;
    assert!(events.try_recv().is_err(), "startup gate remains held");
    finish.add_permits(1);
    events.recv().await.unwrap();
    finish.add_permits(1);
    assert!(second.await.unwrap().is_ok());
    worker.shutdown().await;
    assert_eq!(
        stops.load(Ordering::SeqCst),
        2,
        "abandoned startup instance is explicitly stopped"
    );
}

#[tokio::test(start_paused = true)]
async fn admission_wait_is_cumulative_across_preparation_and_execution() {
    let (manifest_send, mut manifests) = mpsc::unbounded_channel();
    let preparation_gate = Arc::new(Semaphore::new(1));
    let repo = Arc::new(Repository {
        calls: AtomicUsize::new(0),
        failures: 0,
        permanent: false,
        entered: manifest_send,
        gate: Some(preparation_gate.clone()),
    });
    let (entered, mut startup) = mpsc::unbounded_channel();
    let finish = Arc::new(Semaphore::new(0));
    let mut registry = RuntimeRegistry::default();
    registry.register(
        RuntimeKind::Wasm,
        ControlledStartup {
            entered,
            finish: finish.clone(),
            stops: Arc::new(AtomicUsize::new(0)),
        },
    );
    let mut policy = WorkerPolicy::default();
    policy.preparation_concurrency = 1;
    policy.admission_timeout = Duration::from_secs(1);
    let pool = InstancePool::new(
        Arc::new(registry),
        PoolConfig {
            concurrency: 1,
            max_idle_instances: 0,
            ..Default::default()
        },
    );
    let worker = Arc::new(Worker::with_policy(pool, repo, policy).unwrap());
    let first = tokio::spawn({
        let worker = worker.clone();
        async move { worker.invoke(Digest::new(b"a"), request()).await }
    });
    manifests.recv().await.unwrap();
    startup.recv().await.unwrap();
    // Occupy preparation with a second request while execution is full.
    let second = tokio::spawn({
        let worker = worker.clone();
        async move { worker.invoke(Digest::new(b"b"), request()).await }
    });
    manifests.recv().await.unwrap();
    let started = tokio::time::Instant::now();
    let third = tokio::spawn({
        let worker = worker.clone();
        async move { worker.invoke(Digest::new(b"c"), request()).await }
    });
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(500)).await;
    preparation_gate.add_permits(2);
    manifests.recv().await.unwrap(); // third now leaves preparation for execution
    let result = third.await.unwrap();
    assert!(matches!(
        result,
        Err(WorkerError::Runtime(RuntimeError::Timeout("admission")))
    ));
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(1),
        "execution gate must not reset the waiting allowance"
    );
    first.abort();
    let _ = first.await;
    second.abort();
    let _ = second.await;
    finish.add_permits(1);
    worker.shutdown().await;
}

struct Echo;
#[async_trait]
impl Instance for Echo {
    async fn invoke(&mut self, _: InvokeRequest) -> Result<InvokeResponse, RuntimeError> {
        Ok(InvokeResponse {
            result: Some(noctiforge_protocol::invocation::invoke_response::Result::Output(vec![])),
        })
    }
    async fn stop(self: Box<Self>) -> Result<(), RuntimeError> {
        Ok(())
    }
}
#[async_trait]
impl Runtime for Echo {
    async fn start(&self, _: RuntimeConfig) -> Result<Box<dyn Instance>, RuntimeError> {
        Ok(Box::new(Echo))
    }
}
fn request() -> InvokeRequest {
    InvokeRequest {
        payload: vec![],
        context: Some(runtime_core::Context {
            invocation_id: noctiforge_observability::new_id(),
            ..Default::default()
        }),
    }
}
fn setup(
    failures: usize,
    permanent: bool,
    gate: Option<Arc<Semaphore>>,
    policy: WorkerPolicy,
) -> (Arc<Worker>, Arc<Repository>, mpsc::UnboundedReceiver<()>) {
    let (send, recv) = mpsc::unbounded_channel();
    let repo = Arc::new(Repository {
        calls: AtomicUsize::new(0),
        failures,
        permanent,
        entered: send,
        gate,
    });
    let mut registry = RuntimeRegistry::default();
    registry.register(RuntimeKind::Wasm, Echo);
    let pool = InstancePool::new(
        Arc::new(registry),
        PoolConfig {
            concurrency: 4,
            ..Default::default()
        },
    );
    (
        Arc::new(Worker::with_policy(pool, repo.clone(), policy).unwrap()),
        repo,
        recv,
    )
}
#[tokio::test]
async fn exactly_three_transient_attempts_and_no_permanent_retry() {
    for (failures, permanent, expected, success) in [
        (2, false, 3, true),
        (3, false, 3, false),
        (0, true, 1, false),
    ] {
        let (worker, repo, _events) = setup(failures, permanent, None, WorkerPolicy::default());
        assert_eq!(
            worker
                .invoke(Digest::new(b"artifact"), request())
                .await
                .is_ok(),
            success
        );
        assert_eq!(repo.calls.load(Ordering::SeqCst), expected);
    }
}
#[tokio::test(start_paused = true)]
async fn download_attempt_timeouts_are_one_then_three_then_five_seconds() {
    let gate = Arc::new(Semaphore::new(0));
    let (worker, repo, mut events) = setup(0, false, Some(gate), WorkerPolicy::default());
    let started = tokio::time::Instant::now();
    let call = tokio::spawn(async move { worker.invoke(Digest::new(b"a"), request()).await });
    for seconds in [0, 1, 4] {
        events.recv().await.unwrap();
        assert_eq!(started.elapsed(), Duration::from_secs(seconds));
    }
    assert!(matches!(
        call.await.unwrap(),
        Err(WorkerError::Runtime(RuntimeError::Timeout(
            "manifest fetch"
        )))
    ));
    assert_eq!(started.elapsed(), Duration::from_secs(9));
    assert_eq!(repo.calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn preparations_have_independent_capacity_and_cancelled_waiters_recover() {
    let gate = Arc::new(Semaphore::new(0));
    let mut policy = WorkerPolicy::default();
    policy.preparation_concurrency = 1;
    let (worker, repo, mut events) = setup(0, false, Some(gate.clone()), policy);
    let first = tokio::spawn({
        let worker = worker.clone();
        async move { worker.invoke(Digest::new(b"a"), request()).await }
    });
    events.recv().await.unwrap();
    assert_eq!(
        worker.available_capacity(),
        4,
        "preparation is not execution admission"
    );
    let second = tokio::spawn({
        let worker = worker.clone();
        async move { worker.invoke(Digest::new(b"b"), request()).await }
    });
    tokio::task::yield_now().await;
    assert_eq!(repo.calls.load(Ordering::SeqCst), 1);
    first.abort();
    let _ = first.await;
    events.recv().await.unwrap();
    gate.add_permits(1);
    assert!(second.await.unwrap().is_ok());
}
#[tokio::test(start_paused = true)]
async fn admission_timeout_does_not_consume_execution_capacity() {
    let gate = Arc::new(Semaphore::new(0));
    let mut policy = WorkerPolicy::default();
    policy.preparation_concurrency = 1;
    policy.admission_timeout = Duration::from_secs(2);
    let (worker, _repo, mut events) = setup(0, false, Some(gate), policy);
    let first = tokio::spawn({
        let worker = worker.clone();
        async move { worker.invoke(Digest::new(b"a"), request()).await }
    });
    events.recv().await.unwrap();
    let result = worker.invoke(Digest::new(b"b"), request()).await;
    assert!(matches!(
        result,
        Err(WorkerError::Runtime(RuntimeError::Timeout("admission")))
    ));
    assert_eq!(worker.available_capacity(), 4);
    first.abort();
    let _ = first.await;
}
