use std::sync::Mutex;

use async_trait::async_trait;
use prost::Message;
use runtime_core::{Instance, InvokeRequest, InvokeResponse, Runtime, RuntimeConfig, RuntimeError};
use wasmtime::{Engine, Linker, Memory, Module, Store, TypedFunc};
use wasmtime_wasi::{WasiCtxBuilder, p1::WasiP1Ctx};

pub struct WasmEngine {
    engine: Result<Engine, String>,
}

impl Default for WasmEngine {
    fn default() -> Self {
        let mut config = wasmtime::Config::new();
        config.consume_fuel(true);
        Self {
            engine: Engine::new(&config).map_err(|error| error.to_string()),
        }
    }
}

pub struct WasmInstance {
    store: Mutex<Store<WasiP1Ctx>>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    run: TypedFunc<(u32, u32), u64>,
    dealloc: TypedFunc<(u32, u32), ()>,
}

#[async_trait]
impl Runtime for WasmEngine {
    async fn start(&self, config: RuntimeConfig) -> Result<Box<dyn Instance>, RuntimeError> {
        let started = std::time::Instant::now();
        tracing::debug!(module_size = config.artifact.len(), "Compiling WASM module");
        let engine = self
            .engine
            .as_ref()
            .map_err(|error| RuntimeError::Start(error.clone()))?;
        let module = Module::new(engine, &config.artifact)
            .map_err(|e| RuntimeError::Start(e.to_string()))?;
        let mut linker = Linker::new(engine);
        wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |ctx| ctx)
            .map_err(|e| RuntimeError::Start(e.to_string()))?;
        // No inherited environment, stdio, or preopened host directories.
        let mut store = Store::new(engine, WasiCtxBuilder::new().build_p1());
        // Cooperative guest execution allows cancellation and bounded server shutdown,
        // even for an infinite guest loop. Fuel is a yielding mechanism, not a quota.
        store
            .set_fuel(u64::MAX)
            .map_err(|error| RuntimeError::Start(error.to_string()))?;
        store
            .fuel_async_yield_interval(Some(10_000))
            .map_err(|error| RuntimeError::Start(error.to_string()))?;
        let instance = linker
            .instantiate_async(&mut store, &module)
            .await
            .map_err(|e| RuntimeError::Start(format!("{e:#}")))?;

        // WASI reactors may export initialization separately from their handlers.
        if let Some(initialize) = instance.get_func(&mut store, "_initialize") {
            tracing::debug!("Initializing WASI reactor");
            initialize
                .typed::<(), ()>(&store)
                .map_err(|e| RuntimeError::Start(format!("{e:#}")))?
                .call_async(&mut store, ())
                .await
                .map_err(|e| RuntimeError::Start(format!("{e:#}")))?;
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
            memory,
            alloc,
            run,
            dealloc,
        }))
    }
}

#[async_trait]
impl Instance for WasmInstance {
    async fn invoke(&mut self, payload: InvokeRequest) -> Result<InvokeResponse, RuntimeError> {
        let store = self
            .store
            .get_mut()
            .map_err(|e| RuntimeError::Execution(e.to_string()))?;
        let request = payload.encode_to_vec();
        tracing::debug!(request_size = request.len(), "Calling WASM handler");
        let len = u32::try_from(request.len())
            .map_err(|_| RuntimeError::Execution("request exceeds WASM32 address space".into()))?;
        let ptr = self
            .alloc
            .call_async(&mut *store, len)
            .await
            .map_err(|e| RuntimeError::Execution(format!("guest alloc failed: {e:#}")))?;
        if ptr == 0 && len != 0 {
            return Err(RuntimeError::Execution("guest allocation failed".into()));
        }
        let request_start =
            usize::try_from(ptr).map_err(|e| RuntimeError::Execution(e.to_string()))?;
        if let Err(error) = self.memory.write(&mut *store, request_start, &request) {
            self.dealloc
                .call_async(&mut *store, (ptr, len))
                .await
                .map_err(|e| RuntimeError::Execution(format!("guest dealloc failed: {e:#}")))?;
            return Err(RuntimeError::Execution(format!("writing request: {error}")));
        }

        // run consumes the request allocation, including on SDK validation errors.
        // Do not free it again, even if the guest traps.
        let packed = self
            .run
            .call_async(&mut *store, (ptr, len))
            .await
            .map_err(|e| RuntimeError::Execution(format!("guest run failed: {e:#}")))?;
        let [l0, l1, l2, l3, p0, p1, p2, p3] = packed.to_le_bytes();
        let len = u32::from_le_bytes([l0, l1, l2, l3]);
        let ptr = u32::from_le_bytes([p0, p1, p2, p3]);
        let start = usize::try_from(ptr).map_err(|e| RuntimeError::Execution(e.to_string()))?;
        let response_len =
            usize::try_from(len).map_err(|e| RuntimeError::Execution(e.to_string()))?;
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
        self.dealloc
            .call_async(&mut *store, (ptr, len))
            .await
            .map_err(|e| RuntimeError::Execution(format!("guest dealloc failed: {e:#}")))?;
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
        assert_execution_error(instance.invoke(request()).await, "guest run failed");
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
