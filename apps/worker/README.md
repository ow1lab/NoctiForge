# Worker gRPC application

The worker is a native, long-running transport around the same `worker::Worker`
used by CLI `invoke`. One resolver, runtime registry and instance pool are created
at startup and shared by all requests. The CLI still runs entirely locally.

For pinned OCI candidates and native distributed invocation smoke, see the
[Core image candidate guide](../../docs/core-image-candidates.md).

## Start

Run commands from the workspace root with the repository's Rust toolchain
(`nix develop` provides the supplied development environment). Configuration uses
Clap flags, like the [artifact application](../artifact/README.md), not TOML.
The storage directory must be writable by the worker process:


```sh
cargo run -p noctiforge-worker -- \
  --listen 127.0.0.1:50052 \
  --storage-path ./worker-artifacts \
  --max-concurrency 30 \
  --idle-timeout-seconds 60
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--listen` | `127.0.0.1:50052` | gRPC socket address |
| `--health-listen` | `127.0.0.1:51052` | Loopback-only HTTP `/healthz` and `/readyz` listener |
| `--storage-path` | `/var/lib/noctiforge/artifact` | Writable filesystem repository/cache |
| `--resource-policy` | unset | Operator YAML resource policy; omitted fields use safe built-in defaults |
| `--remote` | unset | Optional `http://` or `https://` artifact endpoint |
| `--max-concurrency` | `30` | Positive pool invocation capacity |
| `--max-idle-instances` | `60` | Global idle instance limit; zero disables reuse |
| `--idle-timeout-seconds` | `300` | Age at which idle instances expire |
| `--cleanup-interval-seconds` | `30` | Positive idle cleanup interval |
| `--shutdown-timeout-seconds` | `30` | Positive grace period, followed by bounded instance cleanup |

`NOCTIFORGE_ARTIFACT_ENDPOINT` supplies `--remote` when the flag is absent.
`RUST_LOG=debug` enables diagnostic logs. The endpoint is lazy: startup and cached
invocations require no remote connectivity. Local misses fetch, verify and cache
artifacts using the existing resolver. HTTPS uses native certificate roots.

The listener is plaintext and unauthenticated; keep it on loopback or behind a
trusted authenticated TLS proxy. No server reflection is enabled. Tonic's default
message decoding is bounded by the configured complete-request allowance plus
routing-envelope overhead; encoding permits the configured response ceiling.

Use `cargo run -p noctiforge-worker -- --help` for command help. See the
[CLI guide](../cli/README.md) for importing and publishing artifacts.

## Shared resource limits

The Worker owns immutable default limits and hard ceilings. Optional artifact
manifest declarations select memory, handler duration/fuel, and complete response
allowances within those ceilings. Artifact preparation, admission, cold startup,
allocation, handler, and deallocation have independent bounds. Failed instances
are discarded; blocking work retains capacity until actual completion.

Use `--resource-policy worker-policy.yaml` to configure policy. The same file is
accepted by CLI `invoke`. See [resource policy](../../docs/resource-policy.md)
for the complete YAML example, defaults/units, exact public error categories,
scheduler outer-deadline behavior, validation commands, and in-process isolation
limitations. Scheduler selection is not resource-aware and never retries a guest
execution failure on another Worker.

## Optional scheduler registration

Add `--scheduler-endpoint http://127.0.0.1:50053 --worker-id worker-1
--advertise-endpoint http://127.0.0.1:50052` to enable registration. All three are
required together; omit them for unchanged standalone operation.
`NOCTIFORGE_SCHEDULER_ENDPOINT` can supply the scheduler endpoint.
`--heartbeat-interval-seconds` defaults to 5; the negotiated lease may shorten
this interval. Capacity is read from the existing pool, not another counter.
Scheduler outages do not stop direct invocation. Workers reconnect with capped
backoff, re-register unknown sessions, and attempt deregistration on shutdown.
The advertised URL must be reachable from the scheduler, not a wildcard bind
address. See the [cluster guide and architecture diagram](../../README.md#dynamic-scheduler)
for a complete two-worker example and security assumptions, and the
[scheduler guide](../scheduler/README.md) for scheduler configuration.

## Minimal local example with grpcurl

Build/import a WASM artifact implementing NoctiForge's invocation ABI. The CLI
prints its **manifest digest** (not the WASM blob digest):

```sh
cargo run -p cli -- import ./function.wasm
# The CLI stores imports in /var/lib/noctiforge/cli.
# Point this worker at that repository for this local example:
cargo run -p noctiforge-worker -- --storage-path /var/lib/noctiforge/cli
```

In another shell, from the workspace root:

```sh
DIGEST='<manifest digest printed by import>'
# Requires grpcurl and uuidgen. Use a fresh ID for each call.
INVOCATION_ID=$(uuidgen)
# Protobuf JSON encodes bytes as base64; e30= is the payload {}.
grpcurl -plaintext -import-path proto -proto worker/v0/worker.proto \
  -d '{"digest":"'"$DIGEST"'","invocation":{"payload":"e30=","context":{"invocationId":"'"$INVOCATION_ID"'"}}}' \
  127.0.0.1:50052 noctiforge.worker.v0.WorkerService/Invoke
```

The response is the existing invocation protocol: either base64 `output` bytes
or a `problem`. A function-level problem is a successful gRPC response, not a
transport error. Generated Rust consumers can use
`noctiforge_protocol::worker::worker_service_client::WorkerServiceClient`, passing
an `InvokeRequest { digest, invocation: Some(existing_invocation_request) }`.
The invocation protocol and SDK ABI are unchanged. Worker server/transport code
is not generated for WASM targets.

## Remote artifacts and offline execution

```sh
# Terminal 1:
cargo run -p artifact -- --storage-path ./remote-artifacts
# Upload an already imported artifact (use the actual digest):
cargo run -p cli -- push "$DIGEST" --remote http://127.0.0.1:50051
# Terminal 2, using an initially empty cache:
cargo run -p noctiforge-worker -- --storage-path ./worker-cache \
  --remote http://127.0.0.1:50051
```

Invoke with grpcurl as above. Stop the artifact server and invoke again: the
cached manifest and blob remain executable. An uncached artifact with an
unavailable required remote returns `UNAVAILABLE`. Without a remote, a local
miss returns `NOT_FOUND`.

Supply a fresh UUID Invocation ID for each call; Core preserves it and rejects
missing/empty/malformed IDs before execution. CLI `invoke` generates its own ID.
All invocation-related JSON logs carry that ID, with `log_kind=system|guest`.
Guest prints join the same stderr log stream with configurable output limits.
See [observability](../../docs/observability.md) for health semantics and log safety.

Malformed digests, absent invocation messages, missing/malformed Invocation IDs,
and malformed resource declarations return `INVALID_ARGUMENT`. Unsupported runtimes/features and declarations above
Worker ceilings return `FAILED_PRECONDITION`. Artifact/envelope size and guest
memory/table/fuel exhaustion return `RESOURCE_EXHAUSTED`; unexpected execution
errors return a sanitized `INTERNAL`.

The pool waits for capacity under the cumulative admission deadline rather than
immediately rejecting saturation. Admission, download, startup, allocation,
handler, and deallocation deadlines return `DEADLINE_EXCEEDED`. There is no single
overall Worker invocation timeout: each phase has its own default allowance.
Earlier client or scheduler deadlines remain outer boundaries and are never
extended by Worker phase budgets.

## Lifecycle and testing

SIGINT and SIGTERM initiate gRPC draining. Active requests get the configured
grace period; after it expires, the core cancels unfinished work, waits for
instance stops and releases capacity. Instance cleanup has another bounded grace
period. Cleanup runs only once and stops with the server. WASM execution yields
cooperatively using Wasmtime's async fuel mechanism, so even looping guests can
be cancelled without blocking the Tokio executor. Cancelled or failed instances
are stopped rather than returned to the idle pool.

```sh
cargo build -p noctiforge-worker
cargo test -p noctiforge-worker
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
```

Worker tests start real TCP gRPC servers and invoke known WASM fixtures through
the generated client. They cover validation, not-found errors, function problems,
remote downloads, offline caching, concurrent requests, shared-pool reuse and
capacity, cancellation, draining, and bounded shutdown of a nonterminating guest.
