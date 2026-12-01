use runtime_core::RuntimeKind;
use serde::{Deserialize, Serialize};

use super::digest::Digest;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Descriptor {
    pub digest: Digest,
    pub size: u64,
    pub media_type: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactManifest {
    pub schema_version: u32,
    pub main: Descriptor,

    #[serde(flatten)]
    pub runtime: RuntimeSpec,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "runtime", rename_all = "lowercase")]
pub enum RuntimeSpec {
    Wasm,
}
