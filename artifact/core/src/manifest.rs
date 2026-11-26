use runtime_core::RuntimeKind;

use super::digest::Digest;

pub struct Descriptor {
    digest: Digest,
    size: u64,
    media_type: String,
}

pub struct ArtifactManifest {
    schema_version: u32,
    runtime: RuntimeKind,
    entrypoint: String,
    layers: Vec<Descriptor>,
}
