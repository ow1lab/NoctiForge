use tonic::{
    Code, Status,
    codegen::http::{HeaderValue, Response},
};
use worker::{FailureCategory, error::WorkerError};

/// Normalize tonic's pre-decode size rejection before it leaves the transport.
/// Worker handlers never emit `OutOfRange`: their typed failures are mapped below.
/// Inspect only the protocol category, not decoder text or guest diagnostics.
pub fn transport_response<B>(mut response: Response<B>) -> Response<B> {
    if response
        .headers()
        .get("grpc-status")
        .is_some_and(|value| value == "11")
    {
        let headers = response.headers_mut();
        headers.insert("grpc-status", HeaderValue::from_static("8"));
        headers.insert(
            "grpc-message",
            HeaderValue::from_static("RESOURCE_EXHAUSTED: request limit exceeded"),
        );
        headers.remove("grpc-status-details-bin");
    }
    response
}

pub fn status(error: &WorkerError) -> Status {
    // Never return filesystem paths, remote credentials, or guest diagnostics.
    tracing::warn!(category = ?error.category(), "Worker invocation failed");
    let code = match error.category() {
        FailureCategory::NotFound => Code::NotFound,
        FailureCategory::Unavailable => Code::Unavailable,
        FailureCategory::FailedPrecondition => Code::FailedPrecondition,
        FailureCategory::ResourceExhausted => Code::ResourceExhausted,
        FailureCategory::DeadlineExceeded => Code::DeadlineExceeded,
        FailureCategory::InvalidArgument => Code::InvalidArgument,
        FailureCategory::Internal => Code::Internal,
    };
    Status::new(code, error.public_message())
}
