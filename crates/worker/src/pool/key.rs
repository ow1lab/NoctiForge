use artifact_core::Digest;
use runtime_core::RuntimeKind;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PoolKey {
    pub runtime: RuntimeKind,
    pub artifact: Digest,
}
