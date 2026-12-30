mod features;
mod guest_logs;

use std::sync::Mutex;

use async_trait::async_trait;
use guest_logs::GuestLogs;
use prost::Message;
use runtime_core::{
    ExecutionLimits, Instance, InvokeRequest, InvokeResponse, Runtime, RuntimeConfig, RuntimeError,
};
use std::time::Duration;
use tokio::time::{Instant, timeout, timeout_at};
use wasmtime::{Engine, Linker, Memory, Module, ResourceLimiter, Store, Trap, TypedFunc};
use wasmtime_wasi::{WasiCtxBuilder, p1::WasiP1Ctx};

pub struct WasmEngine {
    engine: Result<Engine, String>,
}

impl Default for WasmEngine {
    fn default() -> Self {
        let mut config = wasmtime::Config::new();
        config.consume_fuel(true);
        config.wasm_threads(false);
        config.wasm_shared_everything_threads(false);
        config.wasm_gc(false);
        config.wasm_function_references(false);
        config.wasm_memory64(false);
        Self {
            engine: Engine::new(&config).map_err(|error| error.to_string()),
        }
    }
}

pub struct WasmInstance {
    store: Mutex<Store<StoreData>>,
    limits: ExecutionLimits,
    logs: GuestLogs,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    run: TypedFunc<(u32, u32), u64>,
    dealloc: TypedFunc<(u32, u32), ()>,
}

struct StoreData {
    wasi: WasiP1Ctx,
    memory_bytes: usize,
    table_elements: usize,
    exhausted: bool,
}

impl ResourceLimiter for StoreData {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.memory_bytes {
            self.exhausted = true;
            return Err(wasmtime::Error::msg("guest memory allowance exhausted"));
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.table_elements {
            self.exhausted = true;
            return Err(wasmtime::Error::msg("guest table allowance exhausted"));
        }
        Ok(true)
    }

    fn memories(&self) -> usize {
        1
    }
    fn tables(&self) -> usize {
        1
    }
}

fn guest_error(
    store: &Store<StoreData>,
    error: &wasmtime::Error,
    phase: &'static str,
) -> RuntimeError {
    if store.data().exhausted || error.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel) {
        RuntimeError::ResourceExhausted(phase)
    } else if phase == "startup" {
        RuntimeError::Start(format!("{error:#}"))
    } else {
        RuntimeError::Execution(format!("guest {phase} failed: {error:#}"))
    }
}

async fn call_phase<P: wasmtime::WasmParams + Send + Sync, R: wasmtime::WasmResults + Sync>(
    store: &mut Store<StoreData>,
    function: &TypedFunc<P, R>,
    parameters: P,
    duration: Duration,
    fuel: u64,
    phase: &'static str,
) -> Result<R, RuntimeError> {
    store
        .set_fuel(fuel)
        .map_err(|error| RuntimeError::Execution(error.to_string()))?;
    timeout(duration, function.call_async(&mut *store, parameters))
        .await
        .map_err(|_| RuntimeError::Timeout(phase))?
        .map_err(|error| guest_error(store, &error, phase))
}

async fn startup_cancelled(cancelled: &mut tokio::sync::watch::Receiver<bool>) {
    if cancelled.wait_for(|cancelled| *cancelled).await.is_err() {
        // A dropped sender is not an implicit cancellation request.
        std::future::pending::<()>().await;
    }
}

async fn compile(engine: Engine, artifact: bytes::Bytes) -> Result<Module, RuntimeError> {
    let compilation = noctiforge_observability::scope_current(async move {
        features::check(&artifact)?;
        Module::new(&engine, artifact).map_err(|error| RuntimeError::Start(error.to_string()))
    });
    let span = tracing::Span::current();
    tokio::task::spawn_blocking(move || {
        span.in_scope(|| tokio::runtime::Handle::current().block_on(compilation))
    })
    .await
    .map_err(|error| RuntimeError::Start(error.to_string()))?
}

impl WasmEngine {
    async fn start_inner(
        &self,
        config: RuntimeConfig,
        mut cancelled: tokio::sync::watch::Receiver<bool>,
    ) -> Result<Box<dyn Instance>, RuntimeError> {
        config.limits.validate()?;
        let started = std::time::Instant::now();
        tracing::debug!(module_size = config.artifact.len(), "Compiling WASM module");
        let engine = self
            .engine
            .as_ref()
            .map_err(|error| RuntimeError::Start(error.clone()))?;
        let deadline = Instant::now()
            .checked_add(config.limits.startup_timeout)
            .ok_or_else(|| {
                RuntimeError::InvalidPolicy("startup timeout is unrepresentable".into())
            })?;
        // Await blocking work even after caller cancellation: its pool permits
        // must remain owned until compilation actually finishes.
        let module = compile(engine.clone(), config.artifact).await?;
        if *cancelled.borrow() || Instant::now() >= deadline {
            return Err(RuntimeError::Timeout("startup"));
        }
        let resources = module.resources_required();
        if resources.num_memories > 1 || resources.num_tables > 1 {
            return Err(RuntimeError::ResourceExhausted("startup"));
        }
        let mut linker = Linker::new(engine);
        wasmtime_wasi::p1::add_to_linker_async(&mut linker, |ctx: &mut StoreData| &mut ctx.wasi)
            .map_err(|e| RuntimeError::Start(e.to_string()))?;
        // No inherited environment, stdio, or preopened host directories.
        let logs = GuestLogs::new(&config.limits);
        let _flush_logs = logs.flush_guard();
        let mut store = Store::new(
            engine,
            StoreData {
                wasi: WasiCtxBuilder::new()
                    .stdout(logs.stream(false))
                    .stderr(logs.stream(true))
                    .build_p1(),
                memory_bytes: config.limits.memory_bytes,
                table_elements: config.limits.table_elements,
                exhausted: false,
            },
        );
        store.limiter(|data| data);
        store
            .set_fuel(config.limits.startup_fuel)
            .map_err(|error| RuntimeError::Start(error.to_string()))?;
        store
            .fuel_async_yield_interval(Some(10_000))
            .map_err(|error| RuntimeError::Start(error.to_string()))?;
        let instance = tokio::select! {
            biased;
            () = startup_cancelled(&mut cancelled) => return Err(RuntimeError::Timeout("startup")),
            result = timeout_at(deadline, linker.instantiate_async(&mut store, &module)) => result,
        }
        .map_err(|_| RuntimeError::Timeout("startup"))?
        .map_err(|error| guest_error(&store, &error, "startup"))?;

        // WASI reactors may export initialization separately from their handlers.
        if let Some(initialize) = instance.get_func(&mut store, "_initialize") {
            tracing::debug!("Initializing WASI reactor");
            let initialize = initialize
                .typed::<(), ()>(&store)
                .map_err(|error| RuntimeError::Start(format!("{error:#}")))?;
            tokio::select! {
                biased;
                () = startup_cancelled(&mut cancelled) => return Err(RuntimeError::Timeout("startup")),
                result = timeout_at(deadline, initialize.call_async(&mut store, ())) => result,
            }
            .map_err(|_| RuntimeError::Timeout("startup"))?
            .map_err(|error| guest_error(&store, &error, "startup"))?;
        }
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| RuntimeError::Start("missing memory export".into()))?;
        let alloc = instance
            .get_typed_func(&mut store, "alloc")
            .map_err(|e| RuntimeError::Start(format!("invalid alloc export: {e:#}")))?;
        let run = instance
            .get_typed_func(&mut store, "run")
            .map_err(|e| RuntimeError::Start(format!("invalid run export: {e:#}")))?;
        let dealloc = instance
            .get_typed_func(&mut store, "dealloc")
            .map_err(|e| RuntimeError::Start(format!("invalid dealloc export: {e:#}")))?;
        tracing::debug!(
            elapsed_ms = started.elapsed().as_millis(),
            "WASM instance initialized and ABI exports validated"
        );
        Ok(Box::new(WasmInstance {
            store: Mutex::new(store),
            limits: config.limits,
            logs,
            memory,
            alloc,
            run,
            dealloc,
        }))
    }
}

#[async_trait]
impl Runtime for WasmEngine {
    async fn start(&self, config: RuntimeConfig) -> Result<Box<dyn Instance>, RuntimeError> {
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        self.start_inner(config, cancelled).await
    }

    async fn start_cancellable(
        &self,
        config: RuntimeConfig,
        cancelled: tokio::sync::watch::Receiver<bool>,
    ) -> Result<Box<dyn Instance>, RuntimeError> {
        self.start_inner(config, cancelled).await
    }
}

#[async_trait]
impl Instance for WasmInstance {
    async fn invoke(&mut self, payload: InvokeRequest) -> Result<InvokeResponse, RuntimeError> {
        let _flush_logs = self.logs.invocation(&self.limits);
        let store = self
            .store
            .get_mut()
            .map_err(|e| RuntimeError::Execution(e.to_string()))?;
        if payload.encoded_len() > self.limits.request_bytes {
            return Err(RuntimeError::ResourceExhausted("request"));
        }
        let request = payload.encode_to_vec();
        tracing::debug!(request_size = request.len(), "Calling WASM handler");
        let len = u32::try_from(request.len())
            .map_err(|_| RuntimeError::Execution("request exceeds WASM32 address space".into()))?;
        let ptr = call_phase(
            store,
            &self.alloc,
            len,
            self.limits.allocation_timeout,
            self.limits.allocation_fuel,
            "allocation",
        )
        .await?;
        if ptr == 0 && len != 0 {
            return Err(RuntimeError::Execution("guest allocation failed".into()));
        }
        let request_start =
            usize::try_from(ptr).map_err(|e| RuntimeError::Execution(e.to_string()))?;
        if let Err(error) = self.memory.write(&mut *store, request_start, &request) {
            call_phase(
                store,
                &self.dealloc,
                (ptr, len),
                self.limits.deallocation_timeout,
                self.limits.deallocation_fuel,
                "deallocation",
            )
            .await?;
            return Err(RuntimeError::Execution(format!("writing request: {error}")));
        }

        // run consumes the request allocation, including on SDK validation errors.
        // Do not free it again, even if the guest traps.
        let packed = call_phase(
            store,
            &self.run,
            (ptr, len),
            self.limits.handler_timeout,
            self.limits.handler_fuel,
            "handler",
        )
        .await?;
        let [l0, l1, l2, l3, p0, p1, p2, p3] = packed.to_le_bytes();
        let len = u32::from_le_bytes([l0, l1, l2, l3]);
        let ptr = u32::from_le_bytes([p0, p1, p2, p3]);
        let start = usize::try_from(ptr).map_err(|e| RuntimeError::Execution(e.to_string()))?;
        let response_len =
            usize::try_from(len).map_err(|e| RuntimeError::Execution(e.to_string()))?;
        if response_len > self.limits.response_bytes {
            return Err(RuntimeError::ResourceExhausted("response"));
        }
        let end = start
            .checked_add(response_len)
            .ok_or_else(|| RuntimeError::Execution("response range overflow".into()))?;
        // Check before allocating a host buffer; guest lengths are untrusted.
        let response = self
            .memory
            .data(&*store)
            .get(start..end)
            .ok_or_else(|| {
                RuntimeError::Execution("response range is outside guest memory".into())
            })?
            .to_vec();
        call_phase(
            store,
            &self.dealloc,
            (ptr, len),
            self.limits.deallocation_timeout,
            self.limits.deallocation_fuel,
            "deallocation",
        )
        .await?;
        let response = InvokeResponse::decode(response.as_slice())
            .map_err(|e| RuntimeError::Execution(format!("invalid Protobuf response: {e}")))?;
        if response.result.is_none() {
            return Err(RuntimeError::Execution(
                "guest response is missing result".into(),
            ));
        }
        tracing::debug!(
            response_size = response_len,
            "WASM handler response decoded"
        );
        Ok(response)
    }

    async fn stop(self: Box<Self>) -> Result<(), RuntimeError> {
        tracing::debug!("Stopping WASM instance");
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::all, clippy::pedantic, clippy::nursery)]
mod tests {
    use super::*;
    use noctiforge_protocol::invocation::{
        Context, Problem, invoke_response::Result as InvocationResult,
    };

    fn request() -> InvokeRequest {
        InvokeRequest {
            payload: br#"{"name":"NoctiForge"}"#.to_vec(),
            context: Some(Context {
                invocation_id: "test-invocation".into(),
                values: [("key".into(), "value".into())].into(),
            }),
        }
    }

    fn wat_bytes(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("\\{b:02x}")).collect()
    }

    // Verify every request byte (including context), ownership transfer, and response
    // deallocation. A second invocation traps if the first response was not freed.
    fn guest(response: &[u8]) -> String {
        let request = request().encode_to_vec();
        format!(
            r#"(module
                (memory (export "memory") 1)
                (data (i32.const 8192) "{}")
                (data (i32.const 16384) "{}")
                (global $live (mut i32) (i32.const 0))
                (func (export "alloc") (param $len i32) (result i32)
                    global.get $live if unreachable end
                    local.get $len i32.const {} i32.ne if unreachable end
                    i32.const 1 global.set $live
                    i32.const 1024)
                (func (export "run") (param $ptr i32) (param $len i32) (result i64)
                    (local $i i32)
                    local.get $ptr i32.const 1024 i32.ne if unreachable end
                    local.get $len i32.const {} i32.ne if unreachable end
                    (loop $check
                        local.get $ptr local.get $i i32.add i32.load8_u
                        i32.const 8192 local.get $i i32.add i32.load8_u
                        i32.ne if unreachable end
                        local.get $i i32.const 1 i32.add local.tee $i
                        local.get $len i32.lt_u br_if $check)
                    i64.const {})
                (func (export "dealloc") (param $ptr i32) (param $len i32)
                    local.get $ptr i32.const 16384 i32.ne if unreachable end
                    local.get $len i32.const {} i32.ne if unreachable end
                    i32.const 0 global.set $live)
            )"#,
            wat_bytes(&request),
            wat_bytes(response),
            request.len(),
            request.len(),
            (16384_u64 << 32) | u64::try_from(response.len()).unwrap(),
            response.len()
        )
    }

    async fn start(source: &str) -> Result<Box<dyn Instance>, RuntimeError> {
        WasmEngine::default()
            .start(RuntimeConfig {
                artifact: wat::parse_str(source).unwrap().into(),
                limits: ExecutionLimits::default(),
            })
            .await
    }

    fn assert_execution_error(result: Result<InvokeResponse, RuntimeError>, message: &str) {
        assert!(
            matches!(result, Err(RuntimeError::Execution(ref e)) if e.contains(message)),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn wasi_clock_wait_cannot_bypass_handler_deadline() {
        let source = r#"(module
            (import "wasi_snapshot_preview1" "poll_oneoff"
                (func $poll (param i32 i32 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (data (i32.const 512) "\0a\00")
            (func (export "alloc") (param i32) (result i32) i32.const 1024)
            (func (export "run") (param i32 i32) (result i64)
                ;; One relative monotonic clock subscription, sleeping 150ms.
                i32.const 16 i32.const 1 i32.store offset=16
                i32.const 16 i64.const 150000000 i64.store offset=24
                i32.const 16 i32.const 128 i32.const 1 i32.const 256 call $poll drop
                i64.const 2199023255554)
            (func (export "dealloc") (param i32 i32)))"#;
        let mut instance = start_limited(
            source,
            ExecutionLimits {
                handler_timeout: Duration::from_millis(5),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            instance.invoke(request()).await,
            Err(RuntimeError::Timeout("handler"))
        ));
    }

    #[tokio::test]
    async fn cancellation_interrupts_reactor_initialization_before_startup_allowance() {
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        let engine = WasmEngine::default();
        let artifact = wat::parse_str(looping_guest("initialization"))
            .unwrap()
            .into();
        let startup = engine.start_cancellable(
            RuntimeConfig {
                artifact,
                limits: ExecutionLimits {
                    startup_timeout: Duration::from_secs(60),
                    startup_fuel: u64::MAX,
                    ..Default::default()
                },
            },
            cancelled,
        );
        let cancellation = async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel.send_replace(true);
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(startup, cancellation)
        })
        .await
        .expect("cancelled initialization should stop promptly");
        assert!(matches!(result, Err(RuntimeError::Timeout("startup"))));
    }

    #[tokio::test]
    async fn closing_cancellation_sender_without_signal_does_not_cancel_startup() {
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        drop(cancel);
        let response = InvokeResponse {
            result: Some(InvocationResult::Output(b"ok".to_vec())),
        };
        let mut instance = WasmEngine::default()
            .start_cancellable(
                RuntimeConfig {
                    artifact: wat::parse_str(guest(&response.encode_to_vec()))
                        .unwrap()
                        .into(),
                    limits: ExecutionLimits::default(),
                },
                cancelled,
            )
            .await
            .unwrap();
        assert_eq!(instance.invoke(request()).await.unwrap(), response);
    }

    #[test]
    fn startup_cancellation_waits_for_blocking_compilation_before_releasing_ownership() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (entered, entered_rx) = tokio::sync::oneshot::channel();
            let (release, release_rx) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                entered.send(()).unwrap();
                release_rx.recv().unwrap();
            });
            entered_rx.await.unwrap();
            let engine = WasmEngine::default();
            let (cancel, cancelled) = tokio::sync::watch::channel(false);
            let mut startup = engine.start_cancellable(
                RuntimeConfig {
                    artifact: wat::parse_str("(module)").unwrap().into(),
                    limits: ExecutionLimits::default(),
                },
                cancelled,
            );
            // Poll startup to queue compilation behind the controlled blocking job.
            std::future::poll_fn(|cx| {
                assert!(startup.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            cancel.send_replace(true);
            std::future::poll_fn(|cx| {
                assert!(
                    startup.as_mut().poll(cx).is_pending(),
                    "cancellation must not abandon the compilation job"
                );
                std::task::Poll::Ready(())
            })
            .await;
            release.send(()).unwrap();
            blocker.await.unwrap();
            let result = tokio::time::timeout(Duration::from_secs(2), startup)
                .await
                .unwrap();
            // Cancellation is checked after compilation, before missing ABI exports.
            assert!(matches!(result, Err(RuntimeError::Timeout("startup"))));
        });
    }

    #[tokio::test]
    async fn rejects_invalid_runtime_allowances_without_panicking() {
        let source = guest(&[]);
        for limits in [
            ExecutionLimits {
                guest_log_bytes: 0,
                ..Default::default()
            },
            ExecutionLimits {
                guest_log_record_bytes: 0,
                ..Default::default()
            },
            ExecutionLimits {
                handler_fuel: 0,
                ..Default::default()
            },
            ExecutionLimits {
                allocation_timeout: Duration::ZERO,
                ..Default::default()
            },
            ExecutionLimits {
                deallocation_timeout: Duration::MAX,
                ..Default::default()
            },
        ] {
            assert!(matches!(
                start_limited(&source, limits).await,
                Err(RuntimeError::InvalidPolicy(_))
            ));
        }
    }

    #[tokio::test]
    async fn rejects_initial_memory_above_allowance() {
        let result = WasmEngine::default()
            .start(RuntimeConfig {
                artifact: wat::parse_str(guest(&[])).unwrap().into(),
                limits: runtime_core::ExecutionLimits {
                    memory_bytes: 65535,
                    ..Default::default()
                },
            })
            .await;
        assert!(matches!(
            result,
            Err(RuntimeError::ResourceExhausted("startup"))
        ));
    }

    async fn start_limited(
        source: &str,
        limits: ExecutionLimits,
    ) -> Result<Box<dyn Instance>, RuntimeError> {
        WasmEngine::default()
            .start(RuntimeConfig {
                artifact: wat::parse_str(source).unwrap().into(),
                limits,
            })
            .await
    }

    #[tokio::test]
    async fn envelopes_are_bounded_including_context_and_problem_details() {
        let response = InvokeResponse {
            result: Some(InvocationResult::Problem(Problem {
                r#type: "failed".into(),
                details: "large details".repeat(10),
            })),
        };
        let source = guest(&response.encode_to_vec());
        let mut instance = start_limited(
            &source,
            ExecutionLimits {
                request_bytes: request().encoded_len() - 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            instance.invoke(request()).await,
            Err(RuntimeError::ResourceExhausted("request"))
        ));
        let mut instance = start_limited(
            &source,
            ExecutionLimits {
                request_bytes: request().encoded_len(),
                response_bytes: response.encoded_len(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(instance.invoke(request()).await.unwrap(), response);
        let mut instance = start_limited(
            &source,
            ExecutionLimits {
                response_bytes: response.encoded_len() - 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            instance.invoke(request()).await,
            Err(RuntimeError::ResourceExhausted("response"))
        ));
    }

    #[tokio::test]
    async fn bounds_memory_and_table_initial_size_and_growth() {
        let response = InvokeResponse {
            result: Some(InvocationResult::Output(b"ok".to_vec())),
        };
        let source = guest(&response.encode_to_vec());
        let mut instance = start_limited(
            &source,
            ExecutionLimits {
                memory_bytes: 65536,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for _ in 0..3 {
            assert_eq!(instance.invoke(request()).await.unwrap(), response);
        }
        for source in [
            source.replace(
                "(memory (export \"memory\") 1)",
                "(memory (export \"memory\") 1) (memory 0)",
            ),
            source.replace(
                "(memory (export \"memory\") 1)",
                "(memory (export \"memory\") 1) (table 11 funcref)",
            ),
            source.replace(
                "(memory (export \"memory\") 1)",
                "(memory (export \"memory\") 1) (table 0 funcref) (table 0 funcref)",
            ),
        ] {
            assert!(matches!(
                start_limited(
                    &source,
                    ExecutionLimits {
                        table_elements: 10,
                        ..Default::default()
                    }
                )
                .await,
                Err(RuntimeError::ResourceExhausted("startup"))
            ));
        }
        let grow_memory = source.replace(
            "(local $i i32)",
            "(local $i i32) i32.const 1 memory.grow drop",
        );
        let mut instance = start_limited(
            &grow_memory,
            ExecutionLimits {
                memory_bytes: 65536,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            instance.invoke(request()).await,
            Err(RuntimeError::ResourceExhausted("handler"))
        ));
        let grow_table = source
            .replacen("(module", "(module (table 10 funcref)", 1)
            .replace(
                "(local $i i32)",
                "(local $i i32) ref.null func i32.const 1 table.grow drop",
            );
        let mut instance = start_limited(
            &grow_table,
            ExecutionLimits {
                table_elements: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            instance.invoke(request()).await,
            Err(RuntimeError::ResourceExhausted("handler"))
        ));
    }

    #[tokio::test]
    async fn rejects_shared_memory_gc_and_thread_instructions_explicitly() {
        for (source, feature) in [
            ("(module (memory 1 1 shared))", "shared memory"),
            ("(module (memory i64 1))", "memory64"),
            ("(module (table i64 0 funcref))", "memory64"),
            (
                "(module (table shared 0 1 funcref))",
                "shared-everything threads",
            ),
            (
                "(module (global (shared i32) (i32.const 0)))",
                "shared-everything threads",
            ),
            ("(module (type (struct (field i32))))", "WASM GC"),
            ("(module (func (param anyref)))", "WASM GC"),
            ("(module (table 0 anyref))", "WASM GC"),
            ("(module (global anyref (ref.null any)))", "WASM GC"),
            ("(module (func (local anyref)))", "WASM GC"),
            ("(module (func atomic.fence))", "threads"),
        ] {
            assert!(
                matches!(start(source).await, Err(RuntimeError::UnsupportedFeature(actual)) if actual == feature)
            );
        }
    }

    #[tokio::test]
    async fn rejects_function_reference_operators_and_types_explicitly() {
        let source = guest(&[]).replacen(
            "(module",
            "(module (type $f (func)) (func $target (type $f)) (elem declare func $target)",
            1,
        );
        for source in [
            source.replace(
                "(local $i i32)",
                "(local $i i32) ref.func $target call_ref $f",
            ),
            source.replacen("(module", "(module (func (param (ref null $f)))", 1),
            source.replacen("(module", "(module (func (param (ref func)))", 1),
            source.replace("(local $i i32)", "(local $i i32) ref.null $f drop"),
            source.replacen("(module", "(module (global funcref (ref.null $f))", 1),
            source.replacen("(module", "(module (table 1 funcref (ref.null $f))", 1),
            source.replacen("(module", "(module (elem declare funcref (ref.null $f))", 1),
        ] {
            assert!(matches!(
                start(&source).await,
                Err(RuntimeError::UnsupportedFeature("function references"))
            ));
        }
    }

    fn looping_guest(phase: &str) -> String {
        let source = guest(&[0x0a, 0x00]);
        match phase {
            "startup" => source.replacen(
                "(module",
                "(module (func $start (loop $forever br $forever)) (start $start)",
                1,
            ),
            "initialization" => source.replacen(
                "(module",
                "(module (func (export \"_initialize\") (loop $forever br $forever))",
                1,
            ),
            "allocation" => source.replace(
                "global.get $live if",
                "(loop $forever br $forever) global.get $live if",
            ),
            "handler" => source.replace(
                "(local $i i32)",
                "(local $i i32) (loop $forever br $forever)",
            ),
            "deallocation" => source.replace(
                "local.get $ptr i32.const 16384",
                "(loop $forever br $forever) local.get $ptr i32.const 16384",
            ),
            _ => panic!("invalid test phase"),
        }
    }

    #[tokio::test]
    async fn finite_fuel_independently_stops_each_guest_phase() {
        for phase in [
            "startup",
            "initialization",
            "allocation",
            "handler",
            "deallocation",
        ] {
            let limits = ExecutionLimits {
                startup_fuel: 10_000,
                allocation_fuel: 10_000,
                handler_fuel: 10_000,
                deallocation_fuel: 10_000,
                ..Default::default()
            };
            let result = match start_limited(&looping_guest(phase), limits).await {
                Ok(mut instance) => instance.invoke(request()).await.map(|_| ()),
                Err(error) => Err(error),
            };
            let expected = if phase == "initialization" {
                "startup"
            } else {
                phase
            };
            assert!(
                matches!(result, Err(RuntimeError::ResourceExhausted(actual)) if actual == expected),
                "{phase}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn elapsed_time_independently_stops_each_guest_phase() {
        for phase in [
            "startup",
            "initialization",
            "allocation",
            "handler",
            "deallocation",
        ] {
            let short = Duration::from_millis(5);
            let limits = ExecutionLimits {
                startup_timeout: if matches!(phase, "startup" | "initialization") {
                    short
                } else {
                    Duration::from_secs(10)
                },
                allocation_timeout: short,
                handler_timeout: short,
                deallocation_timeout: short,
                startup_fuel: u64::MAX,
                allocation_fuel: u64::MAX,
                handler_fuel: u64::MAX,
                deallocation_fuel: u64::MAX,
                ..Default::default()
            };
            let result = match start_limited(&looping_guest(phase), limits).await {
                Ok(mut instance) => instance.invoke(request()).await.map(|_| ()),
                Err(error) => Err(error),
            };
            let expected = if phase == "initialization" {
                "startup"
            } else {
                phase
            };
            assert!(
                matches!(result, Err(RuntimeError::Timeout(actual)) if actual == expected),
                "{phase}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn startup_allocation_and_deallocation_do_not_consume_handler_fuel() {
        let response = InvokeResponse {
            result: Some(InvocationResult::Output(b"ok".to_vec())),
        };
        let count = "(local $count i32) (loop $work local.get $count i32.const 1 i32.add local.tee $count i32.const 1000 i32.lt_u br_if $work)";
        let source = guest(&response.encode_to_vec())
            .replacen(
                "(module",
                &format!("(module (func (export \"_initialize\") {count})"),
                1,
            )
            .replace(
                "(result i32)\n                    global.get $live",
                &format!("(result i32) {count}\n                    global.get $live"),
            )
            .replace(
                "(func (export \"dealloc\") (param $ptr i32) (param $len i32)",
                &format!("(func (export \"dealloc\") (param $ptr i32) (param $len i32) {count}"),
            );
        let mut instance = start_limited(
            &source,
            ExecutionLimits {
                startup_fuel: 20_000,
                allocation_fuel: 20_000,
                deallocation_fuel: 20_000,
                handler_fuel: 2000,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for _ in 0..3 {
            assert_eq!(instance.invoke(request()).await.unwrap(), response);
        }
    }

    #[tokio::test]
    async fn oversized_reported_response_is_rejected_before_range_copy() {
        let source = guest(&[]).replace("i64.const 70368744177664", "i64.const 4294967295");
        let mut instance = start(&source).await.unwrap();
        assert!(matches!(
            instance.invoke(request()).await,
            Err(RuntimeError::ResourceExhausted("response"))
        ));
    }

    #[tokio::test]
    async fn successful_response_exact_envelope_limit_is_accepted() {
        let response = InvokeResponse {
            result: Some(InvocationResult::Output(b"ok".to_vec())),
        };
        let source = guest(&response.encode_to_vec());
        let mut instance = start_limited(
            &source,
            ExecutionLimits {
                response_bytes: response.encoded_len(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(instance.invoke(request()).await.unwrap(), response);
        let mut instance = start_limited(
            &source,
            ExecutionLimits {
                response_bytes: response.encoded_len() - 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            instance.invoke(request()).await,
            Err(RuntimeError::ResourceExhausted("response"))
        ));
    }

    #[tokio::test]
    async fn warm_invocations_receive_fresh_nonaccumulating_handler_fuel() {
        // Request verification costs less than 2000 fuel, so repeated warm calls
        // must reset rather than share one lifetime quota.
        let response = InvokeResponse {
            result: Some(InvocationResult::Output(b"ok".to_vec())),
        };
        let source = guest(&response.encode_to_vec());
        let mut instance = start_limited(
            &source,
            ExecutionLimits {
                handler_fuel: 2000,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for _ in 0..10 {
            assert_eq!(instance.invoke(request()).await.unwrap(), response);
        }
        // Later work cannot spend fuel left over from an earlier cheap call.
        let source = source.replacen("(module", "(module (global $first (mut i32) (i32.const 1))", 1)
            .replace("(local $i i32)", "(local $i i32) global.get $first if i32.const 0 global.set $first else (loop $count local.get $i i32.const 1 i32.add local.tee $i i32.const 500 i32.lt_u br_if $count) i32.const 0 local.set $i end");
        let mut instance = start_limited(
            &source,
            ExecutionLimits {
                handler_fuel: 2000,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(instance.invoke(request()).await.unwrap(), response);
        assert!(matches!(
            instance.invoke(request()).await,
            Err(RuntimeError::ResourceExhausted("handler"))
        ));
    }

    #[tokio::test]
    async fn forwards_request_and_context_and_frees_responses() {
        let expected = InvokeResponse {
            result: Some(InvocationResult::Output(vec![0, 0xff, 0x80])),
        };
        let mut instance = start(&guest(&expected.encode_to_vec())).await.unwrap();
        for _ in 0..3 {
            assert_eq!(instance.invoke(request()).await.unwrap(), expected);
        }
        instance.stop().await.unwrap();
    }

    #[tokio::test]
    async fn preserves_problem() {
        let expected = InvokeResponse {
            result: Some(InvocationResult::Problem(Problem {
                r#type: "echo/empty_message".into(),
                details: "Name cannot be empty".into(),
            })),
        };
        let mut instance = start(&guest(&expected.encode_to_vec())).await.unwrap();
        assert_eq!(instance.invoke(request()).await.unwrap(), expected);
    }

    #[tokio::test]
    async fn frees_malformed_response() {
        let mut instance = start(&guest(&[0xff])).await.unwrap();
        for _ in 0..2 {
            assert_execution_error(
                instance.invoke(request()).await,
                "invalid Protobuf response",
            );
        }
    }

    #[tokio::test]
    async fn rejects_empty_response() {
        let mut instance = start(&guest(&[])).await.unwrap();
        assert_execution_error(instance.invoke(request()).await, "missing result");
    }

    #[tokio::test]
    async fn rejects_out_of_bounds_response() {
        let source = guest(&[]).replace("i64.const 70368744177664", "i64.const 281470681743362");
        let mut instance = start(&source).await.unwrap();
        assert_execution_error(instance.invoke(request()).await, "outside guest memory");
    }

    #[tokio::test]
    async fn reports_guest_trap() {
        let source = guest(&[]).replace("i64.const 70368744177664", "unreachable");
        let mut instance = start(&source).await.unwrap();
        assert_execution_error(instance.invoke(request()).await, "guest handler failed");
    }

    #[tokio::test]
    async fn validates_exports_at_startup() {
        for (old, new, error) in [
            ("(export \"memory\")", "", "memory"),
            ("(export \"alloc\")", "", "alloc"),
            ("(export \"run\")", "", "run"),
            ("(export \"dealloc\")", "", "dealloc"),
            (
                "(export \"run\") (param $ptr i32)",
                "(export \"run\") (param $ptr i64)",
                "run",
            ),
        ] {
            // Removing an export preserves valid WAT; signature mismatch uses a separate module.
            let source = if error == "run" && new.contains("i64") {
                r#"(module (memory (export "memory") 1)
                    (func (export "alloc") (param i32) (result i32) i32.const 1024)
                    (func (export "run") (result i32) i32.const 0)
                    (func (export "dealloc") (param i32 i32)))"#
                    .into()
            } else {
                guest(&[]).replace(old, new)
            };
            assert!(
                matches!(start(&source).await, Err(RuntimeError::Start(e)) if e.contains(error))
            );
        }
    }

    #[tokio::test]
    async fn supports_wasi_and_initializes_reactor_once() {
        let response = InvokeResponse {
            result: Some(InvocationResult::Output(b"ok".to_vec())),
        };
        let source = guest(&response.encode_to_vec())
            .replacen(
                "(module",
                r#"(module
                (import "wasi_snapshot_preview1" "sched_yield" (func $yield (result i32)))
                (global $initialized (mut i32) (i32.const 0))
                (func (export "_initialize")
                    global.get $initialized if unreachable end
                    call $yield drop
                    i32.const 1 global.set $initialized)"#,
                1,
            )
            .replace(
                "global.get $live if",
                "global.get $initialized i32.eqz if unreachable end\n global.get $live if",
            );
        let mut instance = start(&source).await.unwrap();
        for _ in 0..2 {
            assert_eq!(instance.invoke(request()).await.unwrap(), response);
        }
    }
}
