#[allow(clippy::derive_partial_eq_without_eq, clippy::missing_errors_doc)]
pub mod invocation {
    tonic::include_proto!("noctiforge.invocation.v0");
}

#[allow(clippy::derive_partial_eq_without_eq, clippy::missing_errors_doc)]
pub mod artifact {
    tonic::include_proto!("noctiforge.artifact.v0");
}

#[allow(
    clippy::derive_partial_eq_without_eq,
    clippy::missing_errors_doc,
    clippy::default_trait_access,
    clippy::doc_markdown,
    clippy::too_many_lines,
    clippy::missing_const_for_fn,
    clippy::as_conversions
)]
pub mod worker {
    include!(concat!(env!("OUT_DIR"), "/worker/noctiforge.worker.v0.rs"));
}

#[allow(
    clippy::derive_partial_eq_without_eq,
    clippy::missing_errors_doc,
    clippy::default_trait_access,
    clippy::doc_markdown,
    clippy::too_many_lines,
    clippy::missing_const_for_fn,
    clippy::as_conversions
)]
pub mod scheduler {
    include!(concat!(
        env!("OUT_DIR"),
        "/scheduler/noctiforge.scheduler.v0.rs"
    ));
}
