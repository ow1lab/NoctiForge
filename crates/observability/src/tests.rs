#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use serde_json::Value;
use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::prelude::*;

use super::*;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Capture {
    fn records(&self) -> Vec<Value> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn identifiers_are_canonical_and_new_ids_are_v4() {
    let id = new_id();
    assert!(validate_id(&id));
    assert_eq!(Uuid::parse_str(&id).unwrap().get_version_num(), 4);
    assert!(validate_id(&id.to_uppercase()));
    assert!(!validate_id(&format!("urn:uuid:{id}")));
    assert!(!validate_id(&format!("{{{id}}}")));
    assert!(!validate_id(&id.replace('-', "")));
    assert!(!validate_id("not-a-uuid"));
    assert_ne!(id, new_id());
}

#[tokio::test]
#[allow(clippy::async_yields_async)] // Return an unpolled future to verify call-time capture.
async fn scope_current_captures_at_call_and_restores_task_local_context() {
    assert_eq!(current_id(), None);
    let outer = new_id();
    let inner = new_id();
    scope(outer.clone(), async {
        assert_eq!(current_id(), Some(outer.clone()));
        let captured = scope(inner.clone(), async {
            scope_current(async { current_id() })
        })
        .await;
        assert_eq!(current_id(), Some(outer.clone()));
        assert_eq!(tokio::spawn(captured).await.unwrap(), Some(inner));
    })
    .await;
    assert_eq!(current_id(), None);
}

#[tokio::test]
async fn json_records_preserve_correlation_in_spawned_and_blocking_spans() {
    let capture = Capture::default();
    let id = new_id();
    let expected = id.clone();
    let subscriber =
        tracing_subscriber::registry().with(logging::JsonLayer::new("worker", capture.clone()));
    async {
        scope(id, async {
            tracing::info!(
                component = "forged",
                invocation_id = "forged",
                level = "forged",
                message = "host"
            );
            tokio::spawn(
                scope_current(async {
                    tracing::info!("spawned");
                })
                .with_current_subscriber(),
            )
            .await
            .unwrap();
            let span = tracing::Span::current();
            let dispatch = tracing::dispatcher::get_default(Clone::clone);
            tokio::task::spawn_blocking(move || {
                tracing::dispatcher::with_default(&dispatch, || {
                    span.in_scope(|| {
                        tracing::info!("blocking");
                    });
                });
            })
            .await
            .unwrap();
            tracing::info!(
                log_kind = "guest",
                message = "{\"component\":\"forged\",\"invocation_id\":\"forged\"}\nsecond line"
            );
        })
        .await;
    }
    .with_subscriber(subscriber)
    .await;
    let records = capture.records();
    assert_eq!(records.len(), 4);
    for record in &records {
        assert_eq!(record["component"], "worker");
        assert_eq!(record["invocation_id"], expected);
        assert_eq!(record["level"], "INFO");
        assert!(record["timestamp_ms"].is_number());
    }
    assert_eq!(records[0]["log_kind"], "system");
    assert_eq!(records[3]["log_kind"], "guest");
    assert!(
        records[3]["message"]
            .as_str()
            .unwrap()
            .contains("second line")
    );
}

#[tokio::test]
async fn operation_emits_exactly_one_terminal_record_and_drop_retains_identity() {
    let capture = Capture::default();
    let subscriber =
        tracing_subscriber::registry().with(logging::JsonLayer::new("worker", capture.clone()));
    let id = new_id();
    let expected = id.clone();
    async {
        let abandoned = scope(id, async {
            let mut completed = Operation::new("execute");
            completed.finish("ok");
            completed.finish("duplicate");
            Operation::new("cancelled")
        })
        .await;
        assert_eq!(current_id(), None);
        drop(abandoned);
    }
    .with_subscriber(subscriber)
    .await;
    let records = capture.records();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["operation"], "execute");
    assert_eq!(records[0]["outcome"], "ok");
    assert_eq!(records[1]["operation"], "cancelled");
    assert_eq!(records[1]["outcome"], "observation_abandoned");
    for record in records {
        assert_eq!(record["invocation_id"], expected);
        assert!(record["duration_ms"].as_f64().unwrap() >= 0.0);
    }
}

#[tokio::test]
async fn aborted_task_emits_abandoned_and_does_not_leak_context() {
    let capture = Capture::default();
    let subscriber =
        tracing_subscriber::registry().with(logging::JsonLayer::new("worker", capture.clone()));
    let id = new_id();
    let expected = id.clone();
    async {
        let (started, running) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(
            scope(id, async {
                let _operation = Operation::new("execute");
                started.send(()).unwrap();
                std::future::pending::<()>().await;
            })
            .with_current_subscriber(),
        );
        running.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tracing::info!("uncorrelated system record");
    }
    .with_subscriber(subscriber)
    .await;
    let records = capture.records();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["outcome"], "observation_abandoned");
    assert_eq!(records[0]["invocation_id"], expected);
    assert!(records[1].get("invocation_id").is_none());
}

#[tokio::test]
#[allow(clippy::redundant_closure_for_method_calls)] // Method pointer is not lifetime-general enough.
async fn target_only_filter_preserves_correlation_spans_for_blocking_tasks() {
    use tracing_subscriber::filter::{FilterExt, filter_fn};
    let capture = Capture::default();
    let filter = filter_fn(|metadata| metadata.is_span())
        .or(tracing_subscriber::EnvFilter::new("off,worker=info"));
    let subscriber = tracing_subscriber::registry()
        .with(logging::JsonLayer::new("worker", capture.clone()).with_filter(filter));
    let id = new_id();
    let expected = id.clone();
    async {
        scope(id, async {
            let span = tracing::Span::current();
            let dispatch = tracing::dispatcher::get_default(Clone::clone);
            tokio::task::spawn_blocking(move || {
                tracing::dispatcher::with_default(&dispatch, || {
                    span.in_scope(|| {
                        tracing::info!(target: "worker", "blocking execution");
                        tracing::debug!(target: "worker", "filtered debug");
                    });
                });
            })
            .await
            .unwrap();
        })
        .await;
    }
    .with_subscriber(subscriber)
    .await;
    let records = capture.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["invocation_id"], expected);
}
