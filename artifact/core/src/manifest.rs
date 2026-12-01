use runtime_core::RuntimeKind;
use serde::{Deserialize, Serialize};

use super::digest::Digest;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Descriptor {
    digest: Digest,
    size: u64,
    media_type: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactManifest {
    schema_version: u32,
    runtime: RuntimeKind,
    entrypoint: String,
    layers: Vec<Descriptor>,
}
