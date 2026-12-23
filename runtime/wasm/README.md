# WASM runtime

Runs core WASM modules built with the [NoctiForge Rust SDK](https://github.com/ow1lab/noctiforge-sdk-rust), including `wasm32-wasip1` reactors. Set `RuntimeConfig.artifact` to the compiled `.wasm` file. No worker or registry API changes are required.

## SDK ABI

The guest exports:

- `memory`: WASM32 linear memory.
- `alloc(len: u32) -> u32`: allocate a request buffer.
- `run(ptr: u32, len: u32) -> u64`: consume the request and return `(response_ptr << 32) | response_len`.
- `dealloc(ptr: u32, len: u32)`: release the response after the host copies it.
- Optionally `_initialize()`: called once when starting a WASI reactor.

Requests and responses are Protobuf `InvokeRequest` / `InvokeResponse` messages from `proto/invocation/v0/invocation.proto`. The full request, including context, is forwarded unchanged. The Rust SDK expects a JSON payload and a present `Context`; invalid JSON, missing context, and handler errors are returned as `Problem` responses, not runtime failures.

This replaces the old no-argument, five-result `run` ABI; old artifacts must be rebuilt with the SDK.

WASI Preview 1 imports are linked without inherited environment variables, stdio, or preopened host directories. This is not a complete resource-limit policy: guest execution currently has no fuel budget or timeout.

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

The opt-in test checks successful JSON output, application problems, invalid JSON, missing context, and repeated invocation of the same real SDK instance. Unit tests cover request/context forwarding, binary output, memory ownership, malformed responses, export validation, traps, and WASI reactor initialization.
