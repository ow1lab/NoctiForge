//! Core JSON logging, invocation correlation, and operational health serving.

pub mod health;
mod logging;

use std::{future::Future, time::Instant};
use tracing::Instrument;
use uuid::Uuid;

pub use logging::{init, subscriber};

tokio::task_local! {
    static INVOCATION_ID: String;
}

/// Accept the standard hyphenated UUID representation, preserving caller case.
#[must_use]
pub fn validate_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|uuid| uuid.hyphenated().to_string().eq_ignore_ascii_case(id))
}

#[must_use]
pub fn new_id() -> String {
    Uuid::new_v4().hyphenated().to_string()
}

#[must_use]
pub fn current_id() -> Option<String> {
    INVOCATION_ID.try_with(Clone::clone).ok()
}

/// Install correlation in both task-local state and tracing span context.
pub async fn scope<T>(id: String, future: impl Future<Output = T>) -> T {
    let span = tracing::info_span!("invocation", invocation_id = %id);
    INVOCATION_ID.scope(id, future.instrument(span)).await
}

/// Capture correlation now, before the returned future is moved to another task.
pub fn scope_current<T>(future: impl Future<Output = T>) -> impl Future<Output = T> {
    let id = current_id();
    let span = tracing::Span::current();
    async move {
        match id {
            Some(id) => scope(id, future).await,
            None => future.await,
        }
    }
    .instrument(span)
}

/// A terminal observation that survives cancellation or dropping its future.
///
/// The captured span retains correlation even when dropped outside the original
/// task. Call `finish` once on completion; otherwise Drop records `observation_abandoned`.
pub struct Operation {
    span: tracing::Span,
    dispatch: tracing::Dispatch,
    started: Instant,
    finished: bool,
}

impl Operation {
    #[must_use]
    pub fn new(operation: &'static str) -> Self {
        let id = current_id();
        let span = tracing::info_span!("operation", operation, invocation_id = id.as_deref());
        Self {
            span,
            dispatch: tracing::dispatcher::get_default(Clone::clone),
            started: Instant::now(),
            finished: false,
        }
    }

    pub fn finish(&mut self, outcome: &str) {
        if !self.finished {
            tracing::dispatcher::with_default(&self.dispatch, || {
                tracing::info!(parent: &self.span, outcome, duration_ms = self.started.elapsed().as_secs_f64() * 1000.0, "Operation completed");
            });
            self.finished = true;
        }
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        self.finish("observation_abandoned");
    }
}

#[cfg(test)]
mod tests;
