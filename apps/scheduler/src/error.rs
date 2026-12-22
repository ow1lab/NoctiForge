pub fn status(error: scheduler::Error) -> tonic::Status {
    match error {
        scheduler::Error::Invalid => tonic::Status::invalid_argument(error.to_string()),
        scheduler::Error::NotFound => tonic::Status::not_found(error.to_string()),
        scheduler::Error::Unavailable => tonic::Status::unavailable(error.to_string()),
        scheduler::Error::Exhausted => tonic::Status::resource_exhausted(error.to_string()),
    }
}
