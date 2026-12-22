#[allow(clippy::derive_partial_eq_without_eq, clippy::missing_errors_doc)]
pub mod invocation {
    tonic::include_proto!("noctiforge.invocation.v0");
}

#[allow(clippy::derive_partial_eq_without_eq, clippy::missing_errors_doc)]
pub mod artifact {
    tonic::include_proto!("noctiforge.artifact.v0");
}
