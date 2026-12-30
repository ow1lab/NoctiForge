use std::time::Duration;

use runtime_core::{ExecutionLimits, RuntimeError};
use serde_yaml::{Mapping, Value};

use crate::{WorkerPolicy, error::WorkerError};

impl WorkerPolicy {
    /// Read operator-owned resource policy. Absent fields retain built-in defaults.
    ///
    /// # Errors
    /// Rejects unknown fields, noninteger/zero budgets and inconsistent policy.
    pub fn from_yaml(source: &str) -> Result<Self, WorkerError> {
        let value: Value =
            serde_yaml::from_str(source).map_err(|_| invalid("invalid resource policy YAML"))?;
        let fields = mapping(&value)?;
        let mut policy = Self::default();
        for (key, value) in fields {
            match field_name(key)? {
                "defaults" => apply_guest(&mut policy.defaults, mapping(value)?)?,
                "ceilings" => apply_guest(&mut policy.ceilings, mapping(value)?)?,
                "manifest_bytes" => policy.manifest_bytes = bytes(value)?,
                "blob_bytes" => policy.blob_bytes = bytes(value)?,
                "module_bytes" => policy.module_bytes = bytes(value)?,
                "preparation_concurrency" => policy.preparation_concurrency = bytes(value)?,
                "startup_concurrency" => policy.startup_concurrency = bytes(value)?,
                "admission_timeout_ms" => policy.admission_timeout = milliseconds(value)?,
                "request_bytes" => policy.defaults.request_bytes = bytes(value)?,
                "guest_log_bytes" => policy.defaults.guest_log_bytes = bytes(value)?,
                "guest_log_record_bytes" => policy.defaults.guest_log_record_bytes = bytes(value)?,
                "table_elements" => policy.defaults.table_elements = bytes(value)?,
                "startup_timeout_ms" => policy.defaults.startup_timeout = milliseconds(value)?,
                "startup_fuel" => policy.defaults.startup_fuel = number(value)?,
                "allocation_timeout_ms" => {
                    policy.defaults.allocation_timeout = milliseconds(value)?;
                }
                "allocation_fuel" => policy.defaults.allocation_fuel = number(value)?,
                "deallocation_timeout_ms" => {
                    policy.defaults.deallocation_timeout = milliseconds(value)?;
                }
                "deallocation_fuel" => policy.defaults.deallocation_fuel = number(value)?,
                _ => return Err(invalid("unknown resource policy field")),
            }
        }
        policy.validate()?;
        Ok(policy)
    }
}

fn apply_guest(limits: &mut ExecutionLimits, fields: &Mapping) -> Result<(), WorkerError> {
    for (key, value) in fields {
        match field_name(key)? {
            "memory_bytes" => limits.memory_bytes = bytes(value)?,
            "handler_timeout_ms" => limits.handler_timeout = milliseconds(value)?,
            "handler_fuel" => limits.handler_fuel = number(value)?,
            "response_bytes" => limits.response_bytes = bytes(value)?,
            _ => return Err(invalid("unknown guest resource policy field")),
        }
    }
    Ok(())
}

fn invalid(message: &str) -> WorkerError {
    RuntimeError::InvalidPolicy(message.to_owned()).into()
}

fn mapping(value: &Value) -> Result<&Mapping, WorkerError> {
    value
        .as_mapping()
        .ok_or_else(|| invalid("resource policy must contain mappings"))
}

fn field_name(value: &Value) -> Result<&str, WorkerError> {
    value
        .as_str()
        .ok_or_else(|| invalid("resource policy field names must be strings"))
}

fn number(value: &Value) -> Result<u64, WorkerError> {
    value
        .as_u64()
        .filter(|value| *value > 0)
        .ok_or_else(|| invalid("resource policy budgets must be positive integers"))
}

fn bytes(value: &Value) -> Result<usize, WorkerError> {
    usize::try_from(number(value)?).map_err(|_| invalid("resource policy value is unrepresentable"))
}

fn milliseconds(value: &Value) -> Result<Duration, WorkerError> {
    Ok(Duration::from_millis(number(value)?))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn guest_log_budgets_are_operator_owned_and_resolved_unchanged() {
        let policy =
            WorkerPolicy::from_yaml("guest_log_bytes: 4096\nguest_log_record_bytes: 256\n")
                .unwrap();
        let limits = policy.resolve(None).unwrap();
        assert_eq!(limits.guest_log_bytes, 4096);
        assert_eq!(limits.guest_log_record_bytes, 256);
        assert!(WorkerPolicy::from_yaml("guest_log_bytes: 0").is_err());
        assert!(WorkerPolicy::from_yaml("guest_log_record_bytes: 0").is_err());
        assert!(WorkerPolicy::from_yaml("guest_log_bytes: -1").is_err());
        assert!(WorkerPolicy::from_yaml("guest_log_record_bytes: 0.5").is_err());
    }

    #[test]
    fn guest_log_defaults_are_64k_combined_and_8k_per_record() {
        let policy = WorkerPolicy::from_yaml("{}").unwrap();
        assert_eq!(policy.defaults.guest_log_bytes, 64 * 1024);
        assert_eq!(policy.defaults.guest_log_record_bytes, 8 * 1024);
    }
}
