use std::time::Duration;

use artifact_core::manifest::ArtifactResources;
use runtime_core::{ExecutionLimits, RuntimeError};

/// Immutable operator-owned resource policy. Artifact fields replace defaults,
/// never ceilings. Durations are elapsed time; fuel is Wasmtime accounting.
#[derive(Debug, Clone)]
pub struct WorkerPolicy {
    pub defaults: ExecutionLimits,
    pub ceilings: ExecutionLimits,
    pub manifest_bytes: usize,
    pub blob_bytes: usize,
    pub module_bytes: usize,
    pub preparation_concurrency: usize,
    pub startup_concurrency: usize,
    pub admission_timeout: Duration,
}

impl Default for WorkerPolicy {
    fn default() -> Self {
        let defaults = ExecutionLimits::default();
        let mut ceilings = defaults.clone();
        ceilings.memory_bytes = 256 * 1024 * 1024;
        ceilings.handler_fuel = 100_000_000;
        ceilings.response_bytes = 16 * 1024 * 1024;
        Self {
            defaults,
            ceilings,
            manifest_bytes: 64 * 1024,
            blob_bytes: 16 * 1024 * 1024,
            module_bytes: 64 * 1024 * 1024,
            preparation_concurrency: 2,
            startup_concurrency: 2,
            admission_timeout: Duration::from_secs(10),
        }
    }
}

impl WorkerPolicy {
    /// Validate finite budgets before constructing a Worker.
    ///
    /// # Errors
    /// Rejects zero, unrepresentable, or inconsistent limits.
    pub fn validate(&self) -> Result<(), RuntimeError> {
        let defaults = &self.defaults;
        let ceilings = &self.ceilings;
        if [
            self.manifest_bytes,
            self.blob_bytes,
            self.module_bytes,
            self.preparation_concurrency,
            self.startup_concurrency,
            defaults.memory_bytes,
            defaults.response_bytes,
            defaults.request_bytes,
            defaults.table_elements,
            defaults.guest_log_bytes,
            defaults.guest_log_record_bytes,
            ceilings.memory_bytes,
            ceilings.response_bytes,
        ]
        .contains(&0)
            || [
                self.admission_timeout,
                defaults.handler_timeout,
                defaults.startup_timeout,
                defaults.allocation_timeout,
                defaults.deallocation_timeout,
                ceilings.handler_timeout,
            ]
            .iter()
            .any(Duration::is_zero)
            || [
                defaults.handler_fuel,
                defaults.startup_fuel,
                defaults.allocation_fuel,
                defaults.deallocation_fuel,
                ceilings.handler_fuel,
            ]
            .contains(&0)
        {
            return Err(RuntimeError::InvalidPolicy(
                "finite resource budgets must be positive".into(),
            ));
        }
        if defaults.memory_bytes > ceilings.memory_bytes
            || defaults.handler_timeout > ceilings.handler_timeout
            || defaults.handler_fuel > ceilings.handler_fuel
            || defaults.response_bytes > ceilings.response_bytes
        {
            return Err(RuntimeError::InvalidPolicy(
                "Worker defaults exceed hard ceilings".into(),
            ));
        }
        // Guest memory and envelope pointers use the WASM32 ABI. Tokio semaphore
        // and monotonic clock arithmetic also have finite representable ranges.
        if u32::try_from(ceilings.memory_bytes).is_err()
            || u32::try_from(ceilings.response_bytes).is_err()
            || u32::try_from(defaults.request_bytes).is_err()
            || u32::try_from(defaults.table_elements).is_err()
            || self.preparation_concurrency > tokio::sync::Semaphore::MAX_PERMITS
            || self.startup_concurrency > tokio::sync::Semaphore::MAX_PERMITS
            || u32::try_from(self.preparation_concurrency).is_err()
            || [self.manifest_bytes, self.blob_bytes, self.module_bytes]
                .iter()
                .any(|n| {
                    isize::try_from(*n).is_err()
                        || *n == usize::try_from(isize::MAX).unwrap_or(usize::MAX)
                })
            || [
                self.admission_timeout,
                ceilings.handler_timeout,
                defaults.startup_timeout,
                defaults.allocation_timeout,
                defaults.deallocation_timeout,
            ]
            .iter()
            .any(|duration| std::time::Instant::now().checked_add(*duration).is_none())
        {
            return Err(RuntimeError::InvalidPolicy(
                "resource budget is unrepresentable".into(),
            ));
        }
        Ok(())
    }

    /// Select each declaration independently, without modifying the manifest.
    ///
    /// # Errors
    /// Rejects malformed declarations and requests exceeding a hard ceiling.
    pub fn resolve(
        &self,
        resources: Option<&ArtifactResources>,
    ) -> Result<ExecutionLimits, RuntimeError> {
        let mut effective = self.defaults.clone();
        let Some(resources) = resources else {
            return Ok(effective);
        };
        for (requested, ceiling, target, name) in [
            (
                resources.memory_bytes,
                self.ceilings.memory_bytes,
                &mut effective.memory_bytes,
                "memory_bytes",
            ),
            (
                resources.response_bytes,
                self.ceilings.response_bytes,
                &mut effective.response_bytes,
                "response_bytes",
            ),
        ] {
            if let Some(value) = requested {
                let value = usize::try_from(value)
                    .map_err(|_| RuntimeError::InvalidPolicy(format!("invalid {name}")))?;
                if value == 0 || u32::try_from(value).is_err() {
                    return Err(RuntimeError::InvalidPolicy(format!("invalid {name}")));
                }
                if value > ceiling {
                    return Err(RuntimeError::Policy(format!(
                        "{name} exceeds Worker ceiling"
                    )));
                }
                *target = value;
            }
        }
        if let Some(fuel) = resources.handler_fuel {
            if fuel == 0 {
                return Err(RuntimeError::InvalidPolicy(
                    "handler_fuel must be positive".into(),
                ));
            }
            if fuel > self.ceilings.handler_fuel {
                return Err(RuntimeError::Policy(
                    "handler_fuel exceeds Worker ceiling".into(),
                ));
            }
            effective.handler_fuel = fuel;
        }
        if let Some(millis) = resources.handler_timeout_ms {
            let duration = Duration::from_millis(millis);
            if millis == 0 || std::time::Instant::now().checked_add(duration).is_none() {
                return Err(RuntimeError::InvalidPolicy(
                    "invalid handler_timeout_ms".into(),
                ));
            }
            if duration > self.ceilings.handler_timeout {
                return Err(RuntimeError::Policy(
                    "handler_timeout_ms exceeds Worker ceiling".into(),
                ));
            }
            effective.handler_timeout = duration;
        }
        Ok(effective)
    }
}

/// One cumulative waiting allowance, debited only at capacity gates.
pub struct Admission {
    remaining: Duration,
}
impl Admission {
    pub(crate) const fn new(remaining: Duration) -> Self {
        Self { remaining }
    }

    pub(crate) async fn acquire(
        &mut self,
        semaphore: &std::sync::Arc<tokio::sync::Semaphore>,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, RuntimeError> {
        let started = tokio::time::Instant::now();
        // A ready gate consumes no waiting allowance, even after the budget runs out.
        if let Ok(permit) = std::sync::Arc::clone(semaphore).try_acquire_owned() {
            return Ok(permit);
        }
        let result = tokio::time::timeout(
            self.remaining,
            std::sync::Arc::clone(semaphore).acquire_owned(),
        )
        .await;
        self.remaining = self.remaining.saturating_sub(started.elapsed());
        result
            .map_err(|_| RuntimeError::Timeout("admission"))?
            .map_err(|_| RuntimeError::Execution("capacity closed".into()))
    }
}
