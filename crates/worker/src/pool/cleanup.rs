use std::sync::Arc;

use tokio::time::Instant;
use tracing::Instrument;

use super::InstancePool;

impl InstancePool {
    pub async fn cleanup_idle(&self) {
        let now = Instant::now();
        let mut expired = Vec::new();

        {
            let mut idle = self.idle.lock().await;
            idle.retain(|_, instances| {
                expired.extend(instances.extract_if(.., |instance| {
                    now.saturating_duration_since(instance.last_used) >= self.config.idle_timeout
                }));

                !instances.is_empty()
            });
        }

        if !expired.is_empty() {
            tracing::info!(
                count = expired.len(),
                "Stopping expired idle runtime instances"
            );
        }
        // Once removed from idle storage, cleanup owns the whole batch even if
        // the maintenance caller is cancelled while one instance is stopping.
        let task = tokio::spawn(noctiforge_observability::scope_current(
            async move {
                for idle in expired {
                    if idle.instance.stop().await.is_err() {
                        tracing::warn!(
                            event = "runtime.stop_failed",
                            "Failed to stop idle instance"
                        );
                    }
                }
            }
            .instrument(tracing::Span::current()),
        ));
        let _ = task.await;
    }

    pub async fn run_cleanup(self: Arc<Self>) {
        tracing::debug!(interval = ?self.config.cleanup_interval, idle_timeout = ?self.config.idle_timeout, "Starting idle instance cleanup loop");
        let mut interval = tokio::time::interval(self.config.cleanup_interval);

        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            interval.tick().await;
            self.cleanup_idle().await;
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
        time::Duration,
    };

    use async_trait::async_trait;
    use noctiforge_protocol::invocation::invoke_response::Result as InvocationResult;
    use runtime_core::{Instance, InvokeRequest, InvokeResponse, RuntimeError, RuntimeKind};
    use tokio::{
        sync::{Mutex, Semaphore},
        time::Instant,
    };

    use super::super::{IdleInstance, InstancePool, PoolKey};
    use crate::{config::PoolConfig, registry::RuntimeRegistry};

    struct TrackedInstance {
        stops: Arc<AtomicUsize>,
        fail: bool,
    }

    #[async_trait]
    impl Instance for TrackedInstance {
        async fn invoke(
            &mut self,
            _payload: InvokeRequest,
        ) -> Result<InvokeResponse, RuntimeError> {
            Ok(InvokeResponse {
                result: Some(InvocationResult::Output(Vec::new())),
            })
        }

        async fn stop(self: Box<Self>) -> Result<(), RuntimeError> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(RuntimeError::Stop("test stop failure".to_owned()));
            }
            Ok(())
        }
    }

    fn key(artifact: &str) -> PoolKey {
        PoolKey {
            runtime: RuntimeKind::Wasm,
            artifact: artifact_core::Digest::new(artifact.as_bytes()),
        }
    }

    fn pool(timeout: Duration) -> InstancePool {
        InstancePool {
            registry: Arc::new(RuntimeRegistry::default()),
            config: PoolConfig {
                idle_timeout: timeout,
                cleanup_interval: Duration::from_secs(10),
                ..PoolConfig::default()
            },
            semaphore: Arc::new(Semaphore::new(1)),
            idle: Mutex::new(HashMap::new()),
            startup: Arc::new(Semaphore::new(2)),
            admission_timeout: Duration::from_secs(10),
        }
    }

    fn idle(stops: &Arc<AtomicUsize>, last_used: Instant, fail: bool) -> IdleInstance {
        IdleInstance {
            instance: Box::new(TrackedInstance {
                stops: Arc::clone(stops),
                fail,
            }),
            last_used,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cleanup_removes_expired_instances_and_empty_keys_but_keeps_fresh_ones() {
        let pool = pool(Duration::from_secs(5));
        let expired_stops = Arc::new(AtomicUsize::new(0));
        let fresh_stops = Arc::new(AtomicUsize::new(0));
        let now = Instant::now();
        let mut entries = pool.idle.lock().await;
        entries.insert(
            key("mixed"),
            vec![
                idle(&expired_stops, now - Duration::from_secs(5), false),
                idle(&fresh_stops, now - Duration::from_secs(4), false),
            ],
        );
        entries.insert(
            key("expired"),
            vec![idle(&expired_stops, now - Duration::from_secs(6), false)],
        );
        drop(entries);

        pool.cleanup_idle().await;

        assert_eq!(expired_stops.load(Ordering::SeqCst), 2);
        assert_eq!(fresh_stops.load(Ordering::SeqCst), 0);
        let entries = pool.idle.lock().await;
        assert_eq!(entries.get(&key("mixed")).map(Vec::len), Some(1));
        assert!(!entries.contains_key(&key("expired")));
        drop(entries);
    }

    #[tokio::test(start_paused = true)]
    async fn cleanup_continues_stopping_after_stop_failure() {
        let pool = pool(Duration::ZERO);
        let stops = Arc::new(AtomicUsize::new(0));
        pool.idle.lock().await.insert(
            key("module"),
            vec![
                idle(&stops, Instant::now(), true),
                idle(&stops, Instant::now(), false),
            ],
        );

        pool.cleanup_idle().await;

        assert_eq!(stops.load(Ordering::SeqCst), 2);
        assert!(pool.idle.lock().await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn run_cleanup_repeats_at_configured_interval() {
        let pool = Arc::new(pool(Duration::from_secs(5)));
        let stops = Arc::new(AtomicUsize::new(0));
        pool.idle
            .lock()
            .await
            .insert(key("module"), vec![idle(&stops, Instant::now(), false)]);
        let task = tokio::spawn(Arc::clone(&pool).run_cleanup());
        tokio::task::yield_now().await;

        tokio::time::advance(Duration::from_secs(5)).await;
        assert_eq!(stops.load(Ordering::SeqCst), 0);
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;

        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(pool.idle.lock().await.is_empty());
        task.abort();
    }
}
