mod cleanup;
mod instance;
mod key;

use color_eyre::Result;

use std::{collections::HashMap, sync::Arc};

use runtime_core::{Instance, InvokeRequest, InvokeResponse, RuntimeConfig, RuntimeError};
use tokio::{
    sync::{Mutex, Semaphore},
    time::Instant,
};

use crate::{
    config::PoolConfig,
    policy::{Admission, WorkerPolicy},
    registry::RuntimeRegistry,
};

use instance::IdleInstance;
pub use key::PoolKey;

pub struct InstancePool {
    registry: Arc<RuntimeRegistry>,
    config: PoolConfig,
    semaphore: Arc<Semaphore>,
    idle: Mutex<HashMap<PoolKey, Vec<IdleInstance>>>,
    startup: Arc<Semaphore>,
    admission_timeout: std::time::Duration,
}

impl InstancePool {
    #[must_use]
    pub fn new(registry: Arc<RuntimeRegistry>, config: PoolConfig) -> Self {
        tracing::debug!(
            concurrency = config.concurrency,
            max_idle_instances = config.max_idle_instances,
            "Creating runtime instance pool"
        );
        Self {
            registry,
            semaphore: Arc::new(Semaphore::new(config.concurrency)),
            config,
            idle: Mutex::new(HashMap::new()),
            startup: Arc::new(Semaphore::new(2)),
            admission_timeout: std::time::Duration::from_secs(10),
        }
    }

    pub(crate) fn configure_resources(&mut self, policy: &WorkerPolicy) {
        self.startup = Arc::new(Semaphore::new(policy.startup_concurrency));
        self.admission_timeout = policy.admission_timeout;
    }

    /// Capacity currently available in the execution semaphore.
    #[must_use]
    pub fn available_capacity(&self) -> usize {
        self.semaphore.available_permits()
    }

    /// Invokes an instance for the given pool key.
    ///
    /// # Errors
    /// Returns an error if acquiring or invoking the instance fails.
    pub async fn invoke(
        &self,
        key: PoolKey,
        config: RuntimeConfig,
        payload: InvokeRequest,
    ) -> Result<InvokeResponse, RuntimeError> {
        let mut admission = Admission::new(self.admission_timeout);
        self.invoke_admitted(key, config, payload, &mut admission)
            .await
    }

    pub(crate) async fn invoke_admitted(
        &self,
        key: PoolKey,
        config: RuntimeConfig,
        payload: InvokeRequest,
        admission: &mut Admission,
    ) -> Result<InvokeResponse, RuntimeError> {
        let permit = Arc::new(admission.acquire(&self.semaphore).await?);
        let idle = self.idle.lock().await.get_mut(&key).and_then(Vec::pop);
        let mut guard = if let Some(idle) = idle {
            InvocationInstance(Some(idle.instance), Some(permit))
        } else {
            let startup = admission.acquire(&self.startup).await?;
            let runtime = self
                .registry
                .get(key.runtime)
                .ok_or(RuntimeError::Unsupported(key.runtime))?;
            let budget = config.limits.startup_timeout;
            let (mut send, receive) = tokio::sync::oneshot::channel();
            let retained_execution = Arc::clone(&permit);
            // A timed-out/cancelled waiter never aborts blocking compilation.
            // The owned task keeps both permits until the runtime really ends.
            tokio::spawn(async move {
                let _startup = startup;
                let (cancel, cancelled) = tokio::sync::watch::channel(false);
                let startup = runtime.start_cancellable(config, cancelled);
                tokio::pin!(startup);
                let result = tokio::select! {
                    result = &mut startup => result,
                    () = send.closed() => {
                        cancel.send_replace(true);
                        // Cancellation interrupts guest startup but compilation
                        // still owns its permits until the blocking job returns.
                        startup.await
                    }
                }
                .map(|instance| {
                    InvocationInstance(Some(instance), Some(Arc::clone(&retained_execution)))
                });
                // The transfer itself carries ownership. If the receiver drops
                // after send succeeds, its unconsumed guard still runs cleanup.
                let _ = send.send(result);
            });
            tokio::time::timeout(budget, receive)
                .await
                .map_err(|_| RuntimeError::Timeout("startup"))?
                .map_err(|error| RuntimeError::Start(error.to_string()))??
        };
        let result = if let Some(instance) = guard.0.as_mut() {
            instance.invoke(payload).await
        } else {
            return Err(RuntimeError::Execution("Missing runtime instance".into()));
        };
        if result.is_ok() {
            // Keep the guard armed while waiting for idle storage. Cancellation
            // here still owns and stops the instance rather than dropping it.
            let mut idle = self.idle.lock().await;
            let count: usize = idle.values().map(Vec::len).sum();
            if !self.semaphore.is_closed()
                && count < self.config.max_idle_instances
                && let Some(instance) = guard.0.take()
            {
                idle.entry(key).or_default().push(IdleInstance {
                    instance,
                    last_used: Instant::now(),
                });
            }
        }
        guard.stop().await;
        drop(guard);
        result
    }

    /// Reject new work and stop all idle instances. Call after draining invocations.
    pub async fn shutdown(&self) {
        // Cancellation cleanup retains its permit until stop completes.
        let Ok(mut permits) = self.semaphore.acquire().await else {
            return;
        };
        for _ in 1..self.config.concurrency {
            let Ok(permit) = self.semaphore.acquire().await else {
                break;
            };
            permits.merge(permit);
        }
        self.semaphore.close();
        drop(permits);
        let idle = std::mem::take(&mut *self.idle.lock().await);
        let task = tokio::spawn(async move {
            for instance in idle.into_values().flatten() {
                if let Err(error) = instance.instance.stop().await {
                    tracing::warn!(%error, "Failed to stop runtime instance during shutdown");
                }
            }
        });
        let _ = task.await;
    }

    #[cfg(test)]
    async fn acquire(
        &self,
        key: &PoolKey,
        config: RuntimeConfig,
    ) -> Result<Box<dyn Instance>, RuntimeError> {
        let mut idle = self.idle.lock().await;

        if let Some(instances) = idle.get_mut(key)
            && let Some(instance) = instances.pop()
        {
            tracing::debug!(artifact = %key.artifact, runtime = ?key.runtime, "Reusing idle runtime instance");
            return Ok(instance.instance);
        }
        drop(idle);

        let runtime = self
            .registry
            .get(key.runtime)
            .ok_or(RuntimeError::Unsupported(key.runtime))?;

        let started = std::time::Instant::now();
        tracing::info!(artifact = %key.artifact, runtime = ?key.runtime, "Starting runtime instance");
        let instance = runtime.start(config).await?;
        tracing::info!(artifact = %key.artifact, runtime = ?key.runtime, elapsed_ms = started.elapsed().as_millis(), "Runtime instance ready");
        Ok(instance)
    }

    #[cfg(test)]
    async fn release(&self, key: PoolKey, instance: Box<dyn Instance>) -> Result<(), RuntimeError> {
        let mut idle = self.idle.lock().await;

        let count: usize = idle.values().map(Vec::len).sum();

        if !self.semaphore.is_closed() && count < self.config.max_idle_instances {
            tracing::debug!(artifact = %key.artifact, runtime = ?key.runtime, "Returning runtime instance to idle pool");
            idle.entry(key).or_default().push(IdleInstance {
                instance,
                last_used: Instant::now(),
            });

            return Ok(());
        }

        drop(idle);
        tracing::debug!(artifact = %key.artifact, runtime = ?key.runtime, "Idle pool full; stopping runtime instance");
        instance.stop().await
    }
}

// Cancellation drops the invocation future, but still stops the checked-out instance.
struct InvocationInstance(
    Option<Box<dyn Instance>>,
    Option<Arc<tokio::sync::OwnedSemaphorePermit>>,
);

impl InvocationInstance {
    async fn stop(&mut self) {
        if let Some(instance) = self.0.take() {
            let permit = self.1.take();
            // Cleanup is owned even if its waiter is cancelled during stop.
            let task = tokio::spawn(async move {
                let _permit = permit;
                if let Err(error) = instance.stop().await {
                    tracing::warn!(%error, "Failed to stop runtime instance");
                }
            });
            let _ = task.await;
        }
    }
}

impl Drop for InvocationInstance {
    fn drop(&mut self) {
        if let Some(instance) = self.0.take() {
            let permit = self.1.take();
            tokio::spawn(async move {
                let _permit = permit;
                if let Err(error) = instance.stop().await {
                    tracing::warn!(%error, "Failed to stop cancelled runtime instance");
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use async_trait::async_trait;
    use noctiforge_protocol::invocation::invoke_response::Result as InvocationResult;
    use runtime_core::{
        Instance, InvokeRequest, InvokeResponse, Problem, Runtime, RuntimeConfig, RuntimeError,
        RuntimeKind,
    };
    use tokio::{
        sync::{Mutex, Semaphore},
        time::Instant,
    };

    use crate::{config::PoolConfig, registry::RuntimeRegistry};

    use super::{IdleInstance, InstancePool, PoolKey};

    fn request(payload: &[u8]) -> InvokeRequest {
        InvokeRequest {
            payload: payload.to_vec(),
            context: None,
        }
    }

    fn output(payload: Vec<u8>) -> InvokeResponse {
        InvokeResponse {
            result: Some(InvocationResult::Output(payload)),
        }
    }

    struct TestInstance {
        output: Vec<u8>,
    }

    #[async_trait]
    impl Instance for TestInstance {
        async fn invoke(
            &mut self,
            _payload: InvokeRequest,
        ) -> Result<InvokeResponse, RuntimeError> {
            Ok(output(self.output.clone()))
        }

        async fn stop(self: Box<Self>) -> Result<(), RuntimeError> {
            Ok(())
        }
    }

    struct StoppableInstance {
        stops: Arc<AtomicUsize>,
        fail: bool,
    }

    #[async_trait]
    impl Instance for StoppableInstance {
        async fn invoke(
            &mut self,
            _payload: InvokeRequest,
        ) -> Result<InvokeResponse, RuntimeError> {
            Ok(output(Vec::new()))
        }

        async fn stop(self: Box<Self>) -> Result<(), RuntimeError> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(RuntimeError::Stop("test stop failure".to_owned()));
            }
            Ok(())
        }
    }

    struct InvokingInstance {
        payloads: Arc<Mutex<Vec<Vec<u8>>>>,
        stops: Arc<AtomicUsize>,
        fail_invoke: bool,
        problem: bool,
        fail_stop: bool,
    }

    #[async_trait]
    impl Instance for InvokingInstance {
        async fn invoke(&mut self, request: InvokeRequest) -> Result<InvokeResponse, RuntimeError> {
            self.payloads.lock().await.push(request.payload.clone());
            if self.fail_invoke {
                return Err(RuntimeError::Execution("invoke failed".to_owned()));
            }
            if self.problem {
                return Ok(InvokeResponse {
                    result: Some(InvocationResult::Problem(Problem {
                        r#type: "test problem".to_owned(),
                        details: "details".to_owned(),
                    })),
                });
            }
            Ok(output(request.payload))
        }

        async fn stop(self: Box<Self>) -> Result<(), RuntimeError> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            if self.fail_stop {
                return Err(RuntimeError::Stop("stop failed".to_owned()));
            }
            Ok(())
        }
    }

    fn invoking_instance(
        payloads: &Arc<Mutex<Vec<Vec<u8>>>>,
        stops: &Arc<AtomicUsize>,
        fail_invoke: bool,
        problem: bool,
        fail_stop: bool,
    ) -> Box<dyn Instance> {
        Box::new(InvokingInstance {
            payloads: Arc::clone(payloads),
            stops: Arc::clone(stops),
            fail_invoke,
            problem,
            fail_stop,
        })
    }

    struct TestRuntime {
        starts: Arc<AtomicUsize>,
        configs: Arc<Mutex<Vec<Vec<u8>>>>,
        fail: bool,
    }

    #[async_trait]
    impl Runtime for TestRuntime {
        async fn start(&self, config: RuntimeConfig) -> Result<Box<dyn Instance>, RuntimeError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.configs.lock().await.push(config.artifact.to_vec());
            if self.fail {
                return Err(RuntimeError::Start("test failure".to_owned()));
            }
            Ok(Box::new(TestInstance {
                output: config.artifact.to_vec(),
            }))
        }
    }

    fn key(artifact: &str) -> PoolKey {
        PoolKey {
            runtime: RuntimeKind::Wasm,
            artifact: artifact_core::Digest::new(artifact.as_bytes()),
        }
    }

    fn pool(registry: RuntimeRegistry) -> InstancePool {
        InstancePool {
            registry: Arc::new(registry),
            config: PoolConfig::default(),
            semaphore: Arc::new(Semaphore::new(1)),
            idle: Mutex::new(HashMap::new()),
            startup: Arc::new(Semaphore::new(2)),
            admission_timeout: std::time::Duration::from_secs(10),
        }
    }

    type TestRegistry = (RuntimeRegistry, Arc<AtomicUsize>, Arc<Mutex<Vec<Vec<u8>>>>);

    fn registry(fail: bool) -> TestRegistry {
        let starts = Arc::new(AtomicUsize::new(0));
        let configs = Arc::new(Mutex::new(Vec::new()));
        let mut registry = RuntimeRegistry::default();
        registry.register(
            RuntimeKind::Wasm,
            TestRuntime {
                starts: Arc::clone(&starts),
                configs: Arc::clone(&configs),
                fail,
            },
        );
        (registry, starts, configs)
    }

    #[tokio::test]
    async fn acquire_starts_runtime_with_supplied_config_when_no_instance_is_idle() {
        let (registry, starts, configs) = registry(false);
        let pool = pool(registry);
        let config = RuntimeConfig {
            artifact: b"module-a".as_slice().into(),
            limits: runtime_core::ExecutionLimits::default(),
        };

        let result = pool.acquire(&key("module-a"), config).await;

        assert!(result.is_ok());
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(*configs.lock().await, vec![b"module-a".to_vec()]);
    }

    #[tokio::test]
    async fn acquire_reuses_matching_idle_instance_without_starting_runtime() {
        let (registry, starts, _) = registry(false);
        let pool = pool(registry);
        pool.idle.lock().await.insert(
            key("module-a"),
            vec![IdleInstance {
                instance: Box::new(TestInstance {
                    output: b"reused".to_vec(),
                }),
                last_used: Instant::now(),
            }],
        );

        let result = pool
            .acquire(
                &key("module-a"),
                RuntimeConfig {
                    artifact: b"module-a".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
            )
            .await;
        let mut instance = result.ok();
        let output = if let Some(instance) = instance.as_mut() {
            instance.invoke(request(b"input")).await.ok()
        } else {
            None
        };

        assert!(
            matches!(output.and_then(|response| response.result), Some(InvocationResult::Output(output)) if output == b"reused")
        );
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(
            pool.idle
                .lock()
                .await
                .get(&key("module-a"))
                .is_some_and(Vec::is_empty)
        );
    }

    #[tokio::test]
    async fn acquire_does_not_reuse_instance_for_different_artifact() {
        let (registry, starts, _) = registry(false);
        let pool = pool(registry);
        pool.idle.lock().await.insert(
            key("module-a"),
            vec![IdleInstance {
                instance: Box::new(TestInstance {
                    output: b"reused".to_vec(),
                }),
                last_used: Instant::now(),
            }],
        );

        let result = pool
            .acquire(
                &key("module-b"),
                RuntimeConfig {
                    artifact: b"module-b".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
            )
            .await;

        assert!(result.is_ok());
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(
            pool.idle.lock().await.get(&key("module-a")).map(Vec::len),
            Some(1)
        );
    }

    #[tokio::test]
    async fn acquire_reports_unsupported_runtime() {
        let pool = pool(RuntimeRegistry::default());

        let result = pool
            .acquire(
                &key("module-a"),
                RuntimeConfig {
                    artifact: b"module-a".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
            )
            .await;

        assert!(matches!(result, Err(RuntimeError::Unsupported(_))));
    }

    #[tokio::test]
    async fn acquire_propagates_runtime_start_failure() {
        let (registry, starts, _) = registry(true);
        let pool = pool(registry);

        let result = pool
            .acquire(
                &key("module-a"),
                RuntimeConfig {
                    artifact: b"module-a".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
            )
            .await;

        assert!(matches!(result, Err(RuntimeError::Start(message)) if message == "test failure"));
        assert_eq!(starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn invoke_starts_instance_and_caches_it_after_success() {
        let (registry, starts, _) = registry(false);
        let pool = pool(registry);

        let result = pool
            .invoke(
                key("module-a"),
                RuntimeConfig {
                    artifact: b"module-a".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
                request(b"input"),
            )
            .await;

        assert!(
            matches!(result.ok().and_then(|response| response.result), Some(InvocationResult::Output(output)) if output == b"module-a")
        );
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(
            pool.idle.lock().await.get(&key("module-a")).map(Vec::len),
            Some(1)
        );
    }

    #[tokio::test]
    async fn invoke_passes_payload_to_idle_instance_and_releases_it() {
        let pool = pool(RuntimeRegistry::default());
        let payloads = Arc::new(Mutex::new(Vec::new()));
        let stops = Arc::new(AtomicUsize::new(0));
        pool.idle.lock().await.insert(
            key("module-a"),
            vec![IdleInstance {
                instance: invoking_instance(&payloads, &stops, false, false, false),
                last_used: Instant::now(),
            }],
        );

        let result = pool
            .invoke(
                key("module-a"),
                RuntimeConfig {
                    artifact: b"module-a".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
                request(b"request"),
            )
            .await;

        assert!(
            matches!(result.ok().and_then(|response| response.result), Some(InvocationResult::Output(output)) if output == b"request")
        );
        assert_eq!(*payloads.lock().await, vec![b"request".to_vec()]);
        assert_eq!(stops.load(Ordering::SeqCst), 0);
        assert_eq!(
            pool.idle.lock().await.get(&key("module-a")).map(Vec::len),
            Some(1)
        );
    }

    #[tokio::test]
    async fn invoke_problem_result_is_released_as_successful_invocation() {
        let pool = pool(RuntimeRegistry::default());
        let payloads = Arc::new(Mutex::new(Vec::new()));
        let stops = Arc::new(AtomicUsize::new(0));
        pool.idle.lock().await.insert(
            key("module-a"),
            vec![IdleInstance {
                instance: invoking_instance(&payloads, &stops, false, true, false),
                last_used: Instant::now(),
            }],
        );

        let result = pool
            .invoke(
                key("module-a"),
                RuntimeConfig {
                    artifact: b"module-a".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
                request(b"request"),
            )
            .await;

        assert!(
            matches!(result.ok().and_then(|response| response.result), Some(InvocationResult::Problem(Problem { r#type, details })) if r#type == "test problem" && details == "details")
        );
        assert_eq!(stops.load(Ordering::SeqCst), 0);
        assert_eq!(
            pool.idle.lock().await.get(&key("module-a")).map(Vec::len),
            Some(1)
        );
    }

    #[tokio::test]
    async fn invoke_failure_stops_instance_and_returns_original_error() {
        let pool = pool(RuntimeRegistry::default());
        let payloads = Arc::new(Mutex::new(Vec::new()));
        let stops = Arc::new(AtomicUsize::new(0));
        pool.idle.lock().await.insert(
            key("module-a"),
            vec![IdleInstance {
                instance: invoking_instance(&payloads, &stops, true, false, true),
                last_used: Instant::now(),
            }],
        );

        let result = pool
            .invoke(
                key("module-a"),
                RuntimeConfig {
                    artifact: b"module-a".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
                request(b"request"),
            )
            .await;

        assert!(
            matches!(result, Err(RuntimeError::Execution(message)) if message == "invoke failed")
        );
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(
            pool.idle
                .lock()
                .await
                .get(&key("module-a"))
                .is_some_and(Vec::is_empty)
        );
    }

    #[tokio::test]
    async fn invoke_returns_result_even_if_releasing_instance_fails() {
        let mut pool = pool(RuntimeRegistry::default());
        pool.config.max_idle_instances = 0;
        let payloads = Arc::new(Mutex::new(Vec::new()));
        let stops = Arc::new(AtomicUsize::new(0));
        pool.idle.lock().await.insert(
            key("module-a"),
            vec![IdleInstance {
                instance: invoking_instance(&payloads, &stops, false, false, true),
                last_used: Instant::now(),
            }],
        );

        let result = pool
            .invoke(
                key("module-a"),
                RuntimeConfig {
                    artifact: b"module-a".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
                request(b"request"),
            )
            .await;

        assert!(
            matches!(result.ok().and_then(|response| response.result), Some(InvocationResult::Output(output)) if output == b"request")
        );
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(
            pool.idle
                .lock()
                .await
                .get(&key("module-a"))
                .is_some_and(Vec::is_empty)
        );
    }

    #[tokio::test]
    async fn invoke_propagates_acquire_failure() {
        let pool = pool(RuntimeRegistry::default());

        let result = pool
            .invoke(
                key("module-a"),
                RuntimeConfig {
                    artifact: b"module-a".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
                request(b"request"),
            )
            .await;

        assert!(matches!(result, Err(RuntimeError::Unsupported(_))));
        assert!(pool.idle.lock().await.is_empty());
    }

    #[tokio::test]
    async fn invoke_returns_execution_error_when_semaphore_is_closed() {
        let (registry, starts, _) = registry(false);
        let pool = pool(registry);
        pool.semaphore.close();

        let result = pool
            .invoke(
                key("module-a"),
                RuntimeConfig {
                    artifact: b"module-a".as_slice().into(),
                    limits: runtime_core::ExecutionLimits::default(),
                },
                request(b"request"),
            )
            .await;

        assert!(matches!(result, Err(RuntimeError::Execution(_))));
        assert_eq!(starts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn release_caches_instance_with_current_timestamp_below_limit() {
        let pool = pool(RuntimeRegistry::default());
        let stops = Arc::new(AtomicUsize::new(0));
        let before = Instant::now();

        let result = pool
            .release(
                key("module-a"),
                Box::new(StoppableInstance {
                    stops: Arc::clone(&stops),
                    fail: false,
                }),
            )
            .await;
        let after = Instant::now();

        assert!(result.is_ok());
        assert_eq!(stops.load(Ordering::SeqCst), 0);
        let idle = pool.idle.lock().await;
        let cached_recent = idle
            .get(&key("module-a"))
            .and_then(|instances| instances.first())
            .is_some_and(|instance| instance.last_used >= before && instance.last_used <= after);
        drop(idle);
        assert!(cached_recent);
    }

    #[tokio::test]
    async fn release_stops_instance_when_global_idle_limit_is_reached() {
        let mut pool = pool(RuntimeRegistry::default());
        pool.config.max_idle_instances = 1;
        let stops = Arc::new(AtomicUsize::new(0));

        let first = pool
            .release(
                key("module-a"),
                Box::new(StoppableInstance {
                    stops: Arc::clone(&stops),
                    fail: false,
                }),
            )
            .await;
        let second = pool
            .release(
                key("module-b"),
                Box::new(StoppableInstance {
                    stops: Arc::clone(&stops),
                    fail: false,
                }),
            )
            .await;

        assert!(first.is_ok());
        assert!(second.is_ok());
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        let idle = pool.idle.lock().await;
        assert_eq!(idle.get(&key("module-a")).map(Vec::len), Some(1));
        assert!(idle.get(&key("module-b")).is_none());
        drop(idle);
    }

    #[tokio::test]
    async fn release_stops_instance_when_idle_limit_is_zero() {
        let mut pool = pool(RuntimeRegistry::default());
        pool.config.max_idle_instances = 0;
        let stops = Arc::new(AtomicUsize::new(0));

        let result = pool
            .release(
                key("module-a"),
                Box::new(StoppableInstance {
                    stops: Arc::clone(&stops),
                    fail: false,
                }),
            )
            .await;

        assert!(result.is_ok());
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(pool.idle.lock().await.is_empty());
    }

    #[tokio::test]
    async fn release_propagates_stop_failure_when_full() {
        let mut pool = pool(RuntimeRegistry::default());
        pool.config.max_idle_instances = 0;
        let stops = Arc::new(AtomicUsize::new(0));

        let result = pool
            .release(
                key("module-a"),
                Box::new(StoppableInstance {
                    stops: Arc::clone(&stops),
                    fail: true,
                }),
            )
            .await;

        assert!(
            matches!(result, Err(RuntimeError::Stop(message)) if message == "test stop failure")
        );
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(pool.idle.lock().await.is_empty());
    }
}
