use std::time::Duration;

use bytes::Bytes;

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub artifact: Bytes,
    pub limits: ExecutionLimits,
}

/// Per-instance allowances, resolved by the Worker before cold startup.
#[derive(Debug, Clone)]
pub struct ExecutionLimits {
    pub memory_bytes: usize,
    pub handler_timeout: Duration,
    pub handler_fuel: u64,
    pub response_bytes: usize,
    pub request_bytes: usize,
    pub startup_timeout: Duration,
    pub startup_fuel: u64,
    pub allocation_timeout: Duration,
    pub allocation_fuel: u64,
    pub deallocation_timeout: Duration,
    pub deallocation_fuel: u64,
    pub table_elements: usize,
    /// Combined stdout/stderr allowance for one invocation, including startup.
    pub guest_log_bytes: usize,
    /// Maximum guest text bytes per tracing record.
    pub guest_log_record_bytes: usize,
}

impl ExecutionLimits {
    /// Reject zero budgets and durations that cannot form a monotonic deadline.
    ///
    /// # Errors
    /// Returns an invalid-policy failure before guest work begins.
    pub fn validate(&self) -> Result<(), crate::RuntimeError> {
        let sizes = [
            self.memory_bytes,
            self.response_bytes,
            self.request_bytes,
            self.table_elements,
            self.guest_log_bytes,
            self.guest_log_record_bytes,
        ];
        let fuels = [
            self.startup_fuel,
            self.allocation_fuel,
            self.handler_fuel,
            self.deallocation_fuel,
        ];
        let durations = [
            self.startup_timeout,
            self.allocation_timeout,
            self.handler_timeout,
            self.deallocation_timeout,
        ];
        if sizes.contains(&0) || fuels.contains(&0) {
            return Err(crate::RuntimeError::InvalidPolicy(
                "finite resource budgets must be positive".into(),
            ));
        }
        let now = std::time::Instant::now();
        if durations
            .iter()
            .any(|duration| duration.is_zero() || now.checked_add(*duration).is_none())
        {
            return Err(crate::RuntimeError::InvalidPolicy(
                "phase durations must be positive and representable".into(),
            ));
        }
        Ok(())
    }
}

impl Default for ExecutionLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 64 * 1024 * 1024,
            handler_timeout: Duration::from_secs(30),
            handler_fuel: 10_000_000,
            response_bytes: 1024 * 1024,
            request_bytes: 1024 * 1024,
            startup_timeout: Duration::from_secs(10),
            startup_fuel: 50_000_000,
            allocation_timeout: Duration::from_secs(1),
            allocation_fuel: 1_000_000,
            deallocation_timeout: Duration::from_secs(1),
            deallocation_fuel: 1_000_000,
            table_elements: 100_000,
            guest_log_bytes: 64 * 1024,
            guest_log_record_bytes: 8 * 1024,
        }
    }
}
