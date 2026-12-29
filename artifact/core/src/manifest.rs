use serde::{Deserialize, Serialize};

use crate::{ArtifactError, Digest};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Descriptor {
    pub digest: Digest,
    pub size: u64,
    pub media_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactManifest {
    pub schema_version: u32,
    pub main: Descriptor,

    #[serde(flatten)]
    pub runtime: RuntimeSpec,

    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub resources: Option<ArtifactResources>,
}

/// Artifact-authored allowances. Omitted fields use the Worker's defaults.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactResources {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub memory_bytes: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub handler_timeout_ms: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub handler_fuel: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub response_bytes: Option<u64>,
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl ArtifactResources {
    /// Validate declarations independently of any particular Worker's ceilings.
    ///
    /// # Errors
    /// Returns an error for zero or unrepresentable WASM32 byte allowances.
    pub fn validate(&self) -> Result<(), ArtifactError> {
        for (name, value) in [
            ("memory_bytes", self.memory_bytes),
            ("handler_timeout_ms", self.handler_timeout_ms),
            ("handler_fuel", self.handler_fuel),
            ("response_bytes", self.response_bytes),
        ] {
            if value == Some(0) {
                return Err(ArtifactError::InvalidResources(name));
            }
        }
        for (name, value) in [
            ("memory_bytes", self.memory_bytes),
            ("response_bytes", self.response_bytes),
        ] {
            if value.is_some_and(|value| {
                u32::try_from(value).is_err() || isize::try_from(value).is_err()
            }) {
                return Err(ArtifactError::InvalidResources(name));
            }
        }
        if self.handler_timeout_ms.is_some_and(|value| {
            std::time::Instant::now()
                .checked_add(std::time::Duration::from_millis(value))
                .is_none()
        }) {
            return Err(ArtifactError::InvalidResources("handler_timeout_ms"));
        }
        Ok(())
    }
}

impl ArtifactManifest {
    /// Validate resource declarations without resolving Worker compatibility.
    ///
    /// # Errors
    /// Returns an error for invalid declared allowances.
    pub fn validate(&self) -> Result<(), ArtifactError> {
        if let Some(resources) = &self.resources {
            resources.validate()?;
        }
        Ok(())
    }

    /// Address of the canonical YAML representation used by repositories.
    ///
    /// # Errors
    /// Returns an error when the manifest cannot be serialized.
    pub fn digest(&self) -> Result<Digest, ArtifactError> {
        Ok(Digest::new(serde_yaml::to_string(self)?.as_bytes()))
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Hash, Clone)]
#[serde(tag = "runtime", rename_all = "lowercase")]
pub enum RuntimeSpec {
    Wasm,
}
