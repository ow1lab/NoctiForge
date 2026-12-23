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
}

impl ArtifactManifest {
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
