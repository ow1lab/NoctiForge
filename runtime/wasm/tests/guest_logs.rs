//! Real preview1 fd_write exercises the same imports used by SDK print macros.
#![allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::unwrap_used,
    clippy::arithmetic_side_effects
)]

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use noctiforge_observability::scope;
use runtime_core::{
    ExecutionLimits, Instance, InvokeRequest, Runtime, RuntimeConfig, RuntimeError,
};
use runtime_wasm::WasmEngine;
use tracing::{
    Event, Subscriber,
    field::{Field, Visit},
    instrument::WithSubscriber,
};
use tracing_subscriber::{Layer, layer::SubscriberExt};

type Records = Arc<Mutex<Vec<BTreeMap<String, String>>>>;
#[derive(Clone, Default)]
struct Capture(Records);
struct Fields(BTreeMap<String, String>);
impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().into(), format!("{value:?}"));
    }
}
impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut fields = Fields(BTreeMap::new());
        event.record(&mut fields);
        if fields.0.get("log_kind").is_some_and(|kind| kind == "guest") {
            self.0.lock().unwrap().push(fields.0);
        }
    }
}
impl Capture {
    fn records(&self) -> Vec<BTreeMap<String, String>> {
        self.0.lock().unwrap().clone()
    }
    fn text(&self) -> Vec<String> {
        self.records()
            .iter()
            .filter(|r| r["truncated"] == "false")
            .map(|r| r["message"].clone())
            .collect()
    }
    fn truncations(&self) -> usize {
        self.records()
            .iter()
            .filter(|r| r["truncated"] == "true")
            .count()
    }
}

fn guest(init: &[(u32, &[u8])], handler: &[(u32, &[u8])], ending: &str) -> String {
    let mut offset = 2048;
    let mut data = String::new();
    let mut prints = |parts: &[(u32, &[u8])]| {
        parts
            .iter()
            .map(|(fd, bytes)| {
                let here = offset;
                offset += bytes.len();
                let encoded: String = bytes.iter().map(|b| format!("\\{b:02x}")).collect();
                data.push_str(&format!("(data (i32.const {here}) \"{encoded}\")"));
                format!(
                    "i32.const {fd} i32.const {here} i32.const {} call $print",
                    bytes.len()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let init = prints(init);
    let handler = prints(handler);
    format!(
        r#"(module
        (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "poll_oneoff" (func $poll (param i32 i32 i32 i32) (result i32)))
        (memory (export "memory") 2)
        {data}
        (data (i32.const 120000) "\0a\00")
        (func $print (param $fd i32) (param $ptr i32) (param $len i32)
            i32.const 32 local.get $ptr i32.store
            i32.const 36 local.get $len i32.store
            local.get $fd i32.const 32 i32.const 1 i32.const 40 call $write drop)
        (func $sleep
            i32.const 64 i32.const 1 i32.store offset=16
            i32.const 64 i64.const 60000000000 i64.store offset=24
            i32.const 64 i32.const 128 i32.const 1 i32.const 256 call $poll drop)
        (func (export "_initialize") {init})
        (func (export "alloc") (param i32) (result i32) i32.const 1024)
        (func (export "run") (param i32 i32) (result i64)
            {handler} {ending} i64.const 515396075520002)
        (func (export "dealloc") (param i32 i32)))"#
    )
}
async fn start(source: &str, limits: ExecutionLimits) -> Result<Box<dyn Instance>, RuntimeError> {
    WasmEngine::default()
        .start(RuntimeConfig {
            artifact: wat::parse_str(source).unwrap().into(),
            limits,
        })
        .await
}
fn request() -> InvokeRequest {
    // Deliberately spoofed envelope ID: attribution must only use the host scope.
    InvokeRequest {
        context: Some(runtime_core::Context {
            invocation_id: "guest-spoof".into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn wasi_lines_partial_flush_and_guest_json_remain_untrusted_text() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    scope("host-id".into(), async {
        let source = guest(
            &[],
            &[
                (1, b"hel"),
                (1, b"lo\n\n"),
                (2, b"{\"invocation_id\":\"spoof\",\"component\":\"evil\"}"),
                (1, b"last"),
            ],
            "",
        );
        let mut instance = start(&source, ExecutionLimits::default()).await.unwrap();
        instance.invoke(request()).await.unwrap();
        assert_eq!(
            capture.text(),
            vec![
                "hello",
                "",
                "last",
                "{\"invocation_id\":\"spoof\",\"component\":\"evil\"}"
            ]
        );
        let records = capture.records();
        assert!(
            records
                .iter()
                .all(|r| r["invocation_id"] == "host-id" && !r.contains_key("component"))
        );
        assert_eq!(records.last().unwrap()["stream"], "stderr");
        instance.stop().await.unwrap();
    })
    .with_subscriber(subscriber)
    .await;
}

#[tokio::test]
async fn startup_and_handler_share_budget_then_warm_invocations_reset_attribution_and_budget() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    async {
        let limits = ExecutionLimits {
            guest_log_bytes: 8,
            guest_log_record_bytes: 8,
            ..Default::default()
        };
        let source = guest(&[(1, b"init\n")], &[(2, b"abcdef\n")], "");
        let mut instance = scope("first".into(), start(&source, limits)).await.unwrap();
        scope("first".into(), instance.invoke(request()))
            .await
            .unwrap();
        assert_eq!(capture.text(), vec!["init", "abc"]);
        assert_eq!(capture.truncations(), 1);
        scope("second".into(), instance.invoke(request()))
            .await
            .unwrap();
        scope("second".into(), instance.invoke(request()))
            .await
            .unwrap();
        assert_eq!(capture.text(), vec!["init", "abc", "abcdef", "abcdef"]);
        let records = capture.records();
        assert!(records[..3].iter().all(|r| r["invocation_id"] == "first"));
        assert!(records[3..].iter().all(|r| r["invocation_id"] == "second"));
        assert_eq!(capture.truncations(), 1);
    }
    .with_subscriber(subscriber)
    .await;
}

#[tokio::test]
async fn unrelated_startup_scope_cannot_consume_the_handler_budget() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    async {
        let source = guest(&[(1, b"12345")], &[(1, b"fresh")], "");
        let limits = ExecutionLimits {
            guest_log_bytes: 5,
            ..Default::default()
        };
        let mut instance = scope("startup".into(), start(&source, limits))
            .await
            .unwrap();
        scope("handler".into(), instance.invoke(request()))
            .await
            .unwrap();
        assert_eq!(capture.text(), vec!["12345", "fresh"]);
        assert_eq!(capture.truncations(), 0);
        assert_eq!(capture.records()[1]["invocation_id"], "handler");
    }
    .with_subscriber(subscriber)
    .await;
}

#[tokio::test]
async fn record_and_combined_stream_limits_drop_excess_without_failing_the_guest() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    scope("bounded".into(), async {
        let long = vec![b'x'; 40_000];
        let source = guest(&[], &[(1, b"12345678\nnext\n"), (2, &long)], "");
        let limits = ExecutionLimits {
            guest_log_bytes: 32,
            guest_log_record_bytes: 4,
            ..Default::default()
        };
        let mut instance = start(&source, limits).await.unwrap();
        instance.invoke(request()).await.unwrap();
        assert_eq!(capture.text(), vec!["1234", "next", "xxxx"]);
        assert!(capture.text().iter().all(|text| text.len() <= 4));
        assert_eq!(capture.truncations(), 1);
    })
    .with_subscriber(subscriber)
    .await;
}

#[tokio::test]
async fn invalid_utf8_is_lossy_and_actual_record_bytes_are_bounded() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    async {
        let source = guest(&[], &[(1, &[0xff, 0xff, 0xff, b'\n'])], "");
        let limits = ExecutionLimits {
            guest_log_record_bytes: 4,
            ..Default::default()
        };
        let mut instance = start(&source, limits).await.unwrap();
        instance.invoke(request()).await.unwrap();
        assert_eq!(capture.text(), vec!["�"]);
        assert_eq!(capture.truncations(), 1);
    }
    .with_subscriber(subscriber)
    .await;
}

#[tokio::test]
async fn partial_lines_flush_on_handler_failure_timeout_and_future_cancellation() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    async {
        for (id, ending) in [
            ("trap", "unreachable"),
            ("timeout", "call $sleep"),
            ("cancel", "call $sleep"),
        ] {
            scope(id.into(), async {
                let source = guest(&[], &[(1, b"partial")], ending);
                let limits = ExecutionLimits {
                    handler_timeout: if id == "timeout" {
                        Duration::from_millis(5)
                    } else {
                        Duration::from_secs(60)
                    },
                    ..Default::default()
                };
                let mut instance = start(&source, limits).await.unwrap();
                if id == "cancel" {
                    assert!(
                        tokio::time::timeout(Duration::from_millis(5), instance.invoke(request()))
                            .await
                            .is_err()
                    );
                } else {
                    assert!(instance.invoke(request()).await.is_err());
                }
                assert_eq!(capture.records().last().unwrap()["invocation_id"], id);
                assert_eq!(capture.text().last().unwrap(), "partial");
                instance.stop().await.unwrap();
            })
            .await;
        }
        assert_eq!(capture.text().len(), 3);
    }
    .with_subscriber(subscriber)
    .await;
}

#[tokio::test]
async fn partial_startup_lines_flush_on_initialization_failure_and_cancellation() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    async {
        for (id, ending) in [("init-trap", "unreachable"), ("init-cancel", "call $sleep")] {
            scope(id.into(), async {
                let source = guest(&[(2, b"ready\n"), (2, b"init partial")], &[], "").replace(
                    "(func (export \"alloc\")",
                    &format!("(func $fail {ending}) (start $fail) (func (export \"alloc\")"),
                );
                // Move failure after the print, inside reactor initialization.
                let source = source
                    .replace("(start $fail)", "")
                    .replace("call $print)", "call $print call $fail)");
                if id == "init-cancel" {
                    let engine = WasmEngine::default();
                    let (cancel, cancelled) = tokio::sync::watch::channel(false);
                    let startup = engine.start_cancellable(
                        RuntimeConfig {
                            artifact: wat::parse_str(&source).unwrap().into(),
                            limits: ExecutionLimits::default(),
                        },
                        cancelled,
                    );
                    let cancellation =
                        async {
                            tokio::time::timeout(Duration::from_secs(10), async {
                                while !capture.records().iter().any(|r| {
                                    r.get("invocation_id").is_some_and(|value| value == id)
                                }) {
                                    tokio::task::yield_now().await;
                                }
                            })
                            .await
                            .unwrap();
                            cancel.send_replace(true);
                        };
                    let (result, ()) = tokio::join!(startup, cancellation);
                    assert!(matches!(result, Err(RuntimeError::Timeout("startup"))));
                } else {
                    assert!(start(&source, ExecutionLimits::default()).await.is_err());
                }
                assert_eq!(capture.records().last().unwrap()["invocation_id"], id);
            })
            .await;
        }
        assert_eq!(
            capture.text(),
            vec!["ready", "init partial", "ready", "init partial"]
        );
    }
    .with_subscriber(subscriber)
    .await;
}

#[tokio::test]
async fn concurrent_instances_keep_buffers_budgets_and_host_ids_independent() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    async {
        let source = guest(&[], &[(1, b"independent")], "call $sleep");
        let limits = ExecutionLimits {
            guest_log_bytes: 5,
            handler_timeout: Duration::from_millis(5),
            ..Default::default()
        };
        let run = |id: &'static str| {
            let source = source.clone();
            let limits = limits.clone();
            scope(id.into(), async move {
                let mut instance = start(&source, limits).await.unwrap();
                assert!(instance.invoke(request()).await.is_err());
            })
        };
        tokio::join!(run("one"), run("two"));
        let records = capture.records();
        for id in ["one", "two"] {
            assert_eq!(
                records
                    .iter()
                    .filter(|r| r["invocation_id"] == id && r["message"] == "indep")
                    .count(),
                1
            );
        }
        assert_eq!(capture.truncations(), 2);
    }
    .with_subscriber(subscriber)
    .await;
}

#[tokio::test]
async fn wasm_start_section_output_uses_the_triggering_invocations_budget() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    scope("start-section".into(), async {
        let source = guest(&[(1, b"start\n")], &[(2, b"handler")], "").replace(
            "(func (export \"_initialize\")",
            "(start $initialize) (func $initialize",
        );
        let limits = ExecutionLimits {
            guest_log_bytes: 8,
            ..Default::default()
        };
        let mut instance = start(&source, limits).await.unwrap();
        instance.invoke(request()).await.unwrap();
        assert_eq!(capture.text(), vec!["start", "ha"]);
        assert_eq!(capture.truncations(), 1);
        assert!(
            capture
                .records()
                .iter()
                .all(|r| r["invocation_id"] == "start-section")
        );
    })
    .with_subscriber(subscriber)
    .await;
}

#[tokio::test]
async fn lossy_utf8_expansion_cannot_exceed_the_combined_text_budget() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    async {
        let parts = vec![(1, &[0xff, b'\n'][..]); 20];
        let source = guest(&[], &parts, "");
        let limits = ExecutionLimits {
            guest_log_bytes: 20,
            guest_log_record_bytes: 8,
            ..Default::default()
        };
        let mut instance = start(&source, limits).await.unwrap();
        instance.invoke(request()).await.unwrap();
        assert!(capture.text().iter().map(String::len).sum::<usize>() <= 20);
        assert_eq!(capture.truncations(), 1);
    }
    .with_subscriber(subscriber)
    .await;
}
