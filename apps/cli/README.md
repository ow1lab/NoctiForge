# NoctiForge CLI

Import WASM functions, publish artifacts, execute functions locally, and clean the
local artifact cache. `invoke` uses the worker core and WASM runtime in-process;
it does not call the worker or scheduler gRPC services.

All commands below run from the workspace root with the repository's Rust
toolchain. Use `nix develop` if you use the supplied Nix development environment.

## Quick start

The CLI uses `/var/lib/noctiforge/cli` for local storage. The current user must
have write access; there is currently no storage-path flag.

Build a WASM function implementing the [runtime's SDK ABI](../../runtime/wasm/README.md),
then import and invoke it:

```sh
DIGEST=$(cargo run -p cli -- import ./function.wasm)
cargo run -p cli -- invoke "$DIGEST" '{}'
```

Import compresses the WASM file with Zstandard and stores a blob and a WASM
manifest. The printed digest identifies the **manifest**, not the WASM blob.
Invocation passes the payload argument as bytes, with a default invocation
context. SDK functions typically expect JSON.

## Commands

| Command | Purpose |
| --- | --- |
| `import <PATH>` | Compress and store a WASM artifact locally; print its manifest digest |
| `invoke <DIGEST> <PAYLOAD> [--remote <URL>]` | Execute locally, retrieving missing artifacts from an optional remote |
| `push <DIGEST> --remote <URL>` | Validate and upload a local blob and manifest; print the published digest |
| `clean [--dry-run] [--yes]` | Preview or remove local blobs and manifests |

Use `cargo run -p cli -- --help` or append `--help` to a subcommand for usage.
Logs go to stderr; set `RUST_LOG=debug` for diagnostics. Invocation output goes to
stdout, preserving exact response bytes when piped or redirected. Function-level
problems are reported as command errors.

## Publishing and remote caching

Start the [artifact server](../artifact/README.md) in another terminal:

```sh
cargo run -p artifact -- --storage-path ./remote-artifacts
```

Publish an imported artifact and invoke it:

```sh
cargo run -p cli -- push "$DIGEST" --remote http://127.0.0.1:50051
cargo run -p cli -- invoke "$DIGEST" '{}' --remote http://127.0.0.1:50051
```

Both `push` and `invoke` accept `NOCTIFORGE_ARTIFACT_ENDPOINT` instead of
`--remote`; an explicit flag takes precedence. Push requires an endpoint.
Endpoints support HTTP for local development and HTTPS with native certificate
roots and server-certificate verification.

Invocation checks local storage first. Missing remote artifacts are verified and
cached locally; after caching, invocation works without the remote server.
Specifying a remote never moves execution to that server.

## Cleaning local storage

```sh
cargo run -p cli -- clean --dry-run
cargo run -p cli -- clean
# Skip interactive confirmation:
cargo run -p cli -- clean --yes
```

**Unpublished local imports may be permanently lost.** Do not run cleanup
concurrently with imports or invocation. Cleanup never contacts the remote,
preserves the repository root and unrelated files, and does not follow artifact
symlinks. Reported bytes are logical file sizes, not guaranteed reclaimed disk
space.

## Development

```sh
cargo build -p cli
cargo test -p cli
```

See the [worker guide](../worker/README.md) for long-running gRPC execution and
the [scheduler guide](../scheduler/README.md) for routing across workers.
