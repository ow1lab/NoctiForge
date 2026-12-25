# WASM runtime

Runs core WASM modules built with the [NoctiForge Rust SDK](https://github.com/ow1lab/noctiforge-sdk-rust), including `wasm32-wasip1` reactors. Set `RuntimeConfig.artifact` to the compiled `.wasm` file and `RuntimeConfig.limits` to the Worker's resolved `ExecutionLimits` (or `ExecutionLimits::default()` for direct runtime use).

## SDK ABI

The guest exports:

- `memory`: WASM32 linear memory.
- `alloc(len: u32) -> u32`: allocate a request buffer.
- `run(ptr: u32, len: u32) -> u64`: consume the request and return `(response_ptr << 32) | response_len`.
- `dealloc(ptr: u32, len: u32)`: release the response after the host copies it.
- Optionally `_initialize()`: called once when starting a WASI reactor.

Requests and responses are Protobuf `InvokeRequest` / `InvokeResponse` messages from `proto/invocation/v0/invocation.proto`. The full request, including context, is forwarded unchanged. The Rust SDK expects a JSON payload and a present `Context`; invalid JSON, missing context, and handler errors are returned as `Problem` responses, not runtime failures.

This replaces the old no-argument, five-result `run` ABI; old artifacts must be rebuilt with the SDK.

WASI Preview 1 imports are linked asynchronously without inherited environment variables, stdio, or preopened host directories. Asynchronous clock waits such as `poll_oneoff` remain cancellable and cannot block the executor past a guest phase deadline.

## Resource enforcement

Limits are installed before instantiation and remain attached to the store while the instance is idle. The restricted baseline permits one non-shared WASM32 memory and at most one table. Threads/shared memory, WASM GC, memory64, and typed/non-nullable function references are rejected; ordinary nullable `funcref` tables remain supported. Default linear memory is 64 MiB; the operator-owned default table cap is 100,000 elements. Initial allocation and growth both obey these limits.

`ExecutionLimits` uses bytes for memory and complete Protobuf envelopes, `Duration` for elapsed phase allowances, and Wasmtime fuel units for guest computation. Fuel is not milliseconds or a portable instruction count. Startup defaults to 10 seconds/50,000,000 fuel, allocation and deallocation each to 1 second/1,000,000 fuel, and the handler to 30 seconds/10,000,000 fuel. Allocation, handler, and deallocation reset fuel independently on every invocation; startup fuel is shared only by module start and optional reactor initialization. Host request encoding and bounded response copying/decoding are outside handler time/fuel. Request and response envelopes default to 1 MiB, including context and Problem details.

A request's encoded size is checked before encoding, and the guest-reported complete response length is checked before a host copy. Memory/table/fuel failures use typed `ResourceExhausted(phase)` errors; phase expiration uses `Timeout(phase)`. Ordinary traps and malformed responses remain execution failures. An instance must be discarded after any invocation failure or cancellation, rather than returned to idle storage. Runtime errors can contain private diagnostics; public adapters must sanitize them.

Compilation runs as blocking work. Startup uses one absolute deadline spanning feature validation, compilation, instantiation, initialization, and ABI checks, but cannot forcibly terminate compilation. **The pool must own the startup future and its execution/startup permits until it actually finishes**, even if the caller times out or leaves. Do not abort that future on a caller timeout: abandoning the compilation join would let blocking work outlive admission. The caller-facing pool deadline can return earlier while its owned startup task continues retaining capacity. Call `Runtime::start_cancellable(config, cancelled)` from that task and signal a `true` watch value when its caller leaves: compilation is still awaited, then cancellation is checked before instantiation. During module start and reactor initialization the signal safely interrupts cooperative guest execution. Closing the watch sender without setting `true` does not cancel startup. The default trait implementation for other runtimes finishes ordinary startup rather than assuming it can abandon underlying work.

These are in-process protections, not an aggregate process-memory/RSS or OS CPU limit. Compiled code, metadata, host buffers, stack/virtual-address reservations, active instances, and retained idle instances still contribute to process footprint.

## Build and verify with the Rust SDK

In the SDK checkout, enter the SDK's own development environment (with the
`wasm32-wasip1` Rust target available), then build:

```sh
cargo build -p echo --target wasm32-wasip1
```

The SDK's Git dependency on NoctiForge must include the WASM-compatible protocol changes from this branch. Until those changes are available upstream, build with a local Cargo override (replace `/path/to/NoctiForge`):

```sh
cargo build -p echo --target wasm32-wasip1 \
  --config 'patch."https://github.com/ow1lab/NoctiForge.git".noctiforge-protocol.path="/path/to/NoctiForge/crates/protocol"'
```

Then, in this repository:

```sh
nix develop
cargo test -p runtime-wasm
NOCTIFORGE_SDK_WASM=/path/to/noctiforge-sdk-rust/target/wasm32-wasip1/debug/echo.wasm \
  cargo test -p runtime-wasm --test sdk -- --ignored
```

The opt-in test checks successful JSON output, application problems, invalid JSON, missing context, and repeated invocation of the same real SDK instance. Unit tests cover request/context forwarding, binary output, memory ownership, malformed responses, export validation, traps, WASI reactor initialization, envelope boundaries, memory/table restrictions and growth, unsupported features, independent infinite-loop time/fuel bounds, and fresh nonaccumulating fuel on warm invocations.
