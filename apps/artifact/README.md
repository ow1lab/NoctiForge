# Artifact gRPC server

A filesystem-backed repository for NoctiForge artifact blobs and manifests. The
server stores and serves artifacts; it does not execute functions. The CLI and
workers can retrieve artifacts from it and cache them locally.

## Start

Run commands from the workspace root with the repository's Rust toolchain
(`nix develop` provides the supplied development environment):

```sh
cargo run -p artifact -- \
  --listen 127.0.0.1:50051 \
  --storage-path ./artifact-storage
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--listen` | `127.0.0.1:50051` | gRPC socket address |
| `--storage-path` | `/var/lib/noctiforge/artifact` | Filesystem repository for blobs and manifests |

The storage directory must be writable by the server process. Use a persistent
location to retain artifacts across restarts. Set `RUST_LOG=debug` for diagnostic
logs; use `cargo run -p artifact -- --help` for command help.

The listener is **plaintext and unauthenticated**. Keep it on loopback or a
trusted network, or protect it with an authenticated TLS proxy. Do not expose it
publicly as configured. No server reflection is enabled.

## Publish and consume artifacts

In another terminal, import an ABI-compatible WASM function and publish it:

```sh
DIGEST=$(cargo run -p cli -- import ./function.wasm)
cargo run -p cli -- push "$DIGEST" --remote http://127.0.0.1:50051
cargo run -p cli -- invoke "$DIGEST" '{}' --remote http://127.0.0.1:50051
```

The CLI needs write access to `/var/lib/noctiforge/cli`. The digest above is a
**manifest digest**, not a blob digest. `push` uploads the blob before the
manifest. CLI invocation still executes locally and only contacts the server
when an artifact is missing locally.

For a long-running worker with its own cache:

```sh
cargo run -p noctiforge-worker -- \
  --storage-path ./worker-cache \
  --remote http://127.0.0.1:50051
```

See the [CLI guide](../cli/README.md) for publication and local cleanup, and the
[worker guide](../worker/README.md) for gRPC invocation and offline caching.

## API

The service is `noctiforge.artifact.v0.ArtifactService`, defined in
[`proto/artifact/v0/artifact.proto`](../../proto/artifact/v0/artifact.proto).

| RPC | Purpose |
| --- | --- |
| `PutBlob` | Store bytes and return their digest |
| `GetBlob` | Retrieve bytes by blob digest |
| `PutManifest` | Parse and store a YAML artifact manifest, returning its digest |
| `GetManifest` | Retrieve a manifest as YAML bytes by manifest digest |

Malformed digests and invalid manifest YAML return `INVALID_ARGUMENT`; missing
artifacts return `NOT_FOUND`. Requests use unary gRPC messages, not streaming;
Tonic's default message-size limits apply.

With `grpcurl` installed, retrieve a published manifest using the checked-in
schema (Protobuf JSON encodes the response's content bytes as base64):

```sh
grpcurl -plaintext -import-path proto -proto artifact/v0/artifact.proto \
  -d '{"digest":"'"$DIGEST"'"}' \
  127.0.0.1:50051 noctiforge.artifact.v0.ArtifactService/GetManifest
```

## Development

```sh
cargo build -p artifact
cargo test -p artifact
```

Tests cover repository-backed RPC behavior and artifact publication workflows.
