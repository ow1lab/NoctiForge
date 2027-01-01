# Artifact gRPC server

A filesystem-backed repository for NoctiForge artifact blobs and manifests. The
server stores and serves artifacts; it does not execute functions. The CLI and
workers can retrieve artifacts from it and cache them locally.

For pinned Nix-built OCI candidates, isolated writable container storage,
private networking, and native publication/retrieval checks, see
[Artifact-server OCI candidates](../../docs/artifact-image-candidates.md).
These local candidates are not official registry releases.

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
| `--health-listen` | `127.0.0.1:51051` | Loopback-only HTTP `/healthz` and `/readyz` listener |
| `--shutdown-timeout-seconds` | `30` | Positive grace period for draining requests |
| `--storage-path` | `/var/lib/noctiforge/artifact` | Filesystem repository for blobs and manifests |
| `--manifest-bytes` | `65536` (64 KiB) | Maximum actual serialized manifest length in bytes |
| `--blob-bytes` | `16777216` (16 MiB) | Maximum actual stored blob length in bytes, compressed or raw |

The storage directory must be writable by the server process. Use a persistent
location to retain artifacts across restarts. Set `RUST_LOG=debug` for diagnostic
logs; use `cargo run -p artifact -- --help` for command help.

The listener is **plaintext and unauthenticated**. Keep it on loopback or a
trusted network, or protect it with an authenticated TLS proxy. Do not expose it
publicly as configured. No server reflection is enabled.

The server initializes its SQLite store before serving. `/healthz` reports process
liveness; `/readyz` reports initialized storage and an accepting service, not a
guarantee about future disk I/O or the existence of an artifact. SIGINT/SIGTERM
revoke readiness before bounded request draining. JSON stderr logs preserve
Invocation IDs supplied by Worker artifact reads; standalone artifact operations
do not need an Invocation ID. See [observability](../../docs/observability.md) for
the shared probe and correlation contract.

## Publish and consume artifacts

In another terminal, import an ABI-compatible WASM function and publish it:

```sh
DIGEST=$(cargo run -p cli -- import ./function.wasm)
cargo run -p cli -- push "$DIGEST" --remote http://127.0.0.1:50051
cargo run -p cli -- invoke "$DIGEST" '{}' --remote http://127.0.0.1:50051
```

The CLI needs write access to `/var/lib/noctiforge/cli`. The digest above is a
**manifest digest**, not a blob digest. `push` publishes the manifest and blob
together in a single atomic operation. CLI invocation still executes locally
and only contacts the server when an artifact is missing locally.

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
| `Publish` | Validate and atomically publish a manifest and its blob at the expected manifest digest |
| `GetBlob` | Retrieve bytes by blob digest |
| `GetManifest` | Retrieve a manifest as YAML bytes by manifest digest |

`PublishRequest` contains `expected_digest` (a string), `manifest` (YAML bytes),
and `blob` (bytes). Only manifest `schema_version: 1` is accepted. Before any
publication write, the server validates the schema, the blob digest and size,
and the expected digest of the manifest's canonical YAML serialization. Success
returns that manifest digest in `PublishResponse.digest`. Manifest input may
use different YAML formatting, but its address is always the canonical form.

Malformed digests, invalid manifest YAML, unsupported schemas, and digest or
size mismatches return `INVALID_ARGUMENT` without publishing either object.
Missing artifacts on reads return `NOT_FOUND`. The deprecated `PutBlob` and
`PutManifest` RPCs are unavailable; they are not alternate write paths.

Publication is idempotent: retrying the same validated artifact, including
concurrently, returns the same digest without duplicate committed content. A
transport error, timeout, internal/storage error, or invalid confirmation can
mean **publication outcome unknown**, not rollback: the server may already have
committed both objects. Retry the same publication to obtain confirmation. The
remote adapter treats only server-confirmed `INVALID_ARGUMENT` or
`FAILED_PRECONDITION` rejections as definite failures after dispatch. It never
attempts a delete or rollback against an unconfirmed remote publication.

Requests use bounded unary gRPC messages, not streaming. The server configures
transport decoding/encoding bounds for the combined manifest and blob caps plus
128 bytes of Protobuf envelope overhead; the blob cap alone is not the encoded
message cap. Publication checks each actual byte-field length before parsing or
storing. Reads check SQLite-owned borrowed content lengths before copying into
application-owned buffers. Exact-limit objects are accepted; excess objects
return `RESOURCE_EXHAUSTED`. These bounds do not impose an aggregate process RSS
limit or remove SQLite/runtime metadata and transport-buffer overhead.

Worker consumers apply their own bounded-read policy, including when reading
local/offline caches; these service limits are independent, not a substitute for
Worker execution protection. Remote reads bound decoded gRPC messages before
parsing and digest verification. Bounded resolver reads fetch manifest and blob
independently, then cache the verified manifest only after its blob is cached.
The canonical manifest may include optional `resources` declarations, validated
at publication without changing schema version 1; Worker-specific ceiling
compatibility is checked by the Worker, not by this storage service.

There is no authentication, authorization, aggregate quota enforcement, or
public-network hardening in this service.

With `grpcurl` installed, retrieve a published manifest using the checked-in
schema (Protobuf JSON encodes the response's content bytes as base64):

```sh
grpcurl -plaintext -import-path proto -proto artifact/v0/artifact.proto \
  -d '{"digest":"'"$DIGEST"'"}' \
  127.0.0.1:50051 noctiforge.artifact.v0.ArtifactService/GetManifest
```

## Storage and recovery

New publications are staged in a SQLite transaction under
`<storage-path>/publication/artifacts.sqlite3`. The manifest and blob become
readable together only when that transaction commits. A failed or interrupted
uncommitted transaction is rolled back, and repository startup recovers SQLite's
rollback journal. Existing published artifacts and shared blobs are not removed
when a publication fails. This durability depends on a local filesystem that
honors SQLite locking and file/directory synchronization; do not assume the same
guarantees on arbitrary network filesystems.

SQLite is the only artifact storage representation in MVP 0.1.0, including for
independent local cache APIs. Old loose-file `blob/` and `manifest/` entries are
ignored, with no migration, importer, or read fallback. Normal operations leave
those files untouched; artifacts available only there must be re-created or
fetched from a remote. Existing SQLite publications remain usable.

Content reads verify digest integrity. Corruption is an error, not a miss, and is
not automatically repaired. Identical write retries succeed; corrupt or
conflicting stored entries are rejected without overwriting them.

Keep the whole storage directory, including SQLite recovery files, together when
maintaining or backing it up. Do not edit or remove database or journal files
while the service is running.

## Development

```sh
cargo build -p artifact
cargo test -p artifact
```

Tests cover repository-backed RPC behavior and artifact publication workflows.
