# Scheduler gRPC application

An optional, capacity-aware router for digest-addressed invocations. Workers
register and report available capacity; the scheduler selects a worker and
forwards each invocation once. It does not execute WASM, fetch artifacts, or
maintain another execution pool.

**Trusted internal networks only:** registration and invocation are plaintext
and unauthenticated. Registration sessions are not authentication credentials.
Do not expose the service publicly.

For pinned OCI candidates and native distributed invocation smoke, see the
[Core image candidate guide](../../docs/core-image-candidates.md).

## Start

Run commands from the workspace root with the repository's Rust toolchain
(`nix develop` provides the supplied development environment):

```sh
cargo run -p noctiforge-scheduler -- --listen 127.0.0.1:50053
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--listen` | `127.0.0.1:50053` | gRPC socket address |
| `--health-listen` | `127.0.0.1:51053` | Loopback-only HTTP `/healthz` and `/readyz` listener |
| `--heartbeat-timeout-seconds` | `15` | Worker lease duration |
| `--cleanup-interval-seconds` | `5` | Expired-registration cleanup interval |
| `--invocation-timeout-seconds` | `30` | Maximum forwarded invocation duration |
| `--shutdown-timeout-seconds` | `30` | Grace period for draining calls |

All timer values must be positive. Configuration uses Clap flags, not TOML.
Set `RUST_LOG=debug` for diagnostics, or run
`cargo run -p noctiforge-scheduler -- --help` for command help.

## Register a worker

Start the [artifact server](../artifact/README.md) in another terminal:

```sh
cargo run -p artifact -- --storage-path ./cluster/artifacts
```

Then start a worker with a unique ID and an address reachable by the scheduler:

```sh
cargo run -p noctiforge-worker -- \
  --listen 127.0.0.1:50052 \
  --storage-path ./cluster/worker-1 \
  --remote http://127.0.0.1:50051 \
  --scheduler-endpoint http://127.0.0.1:50053 \
  --worker-id worker-1 \
  --advertise-endpoint http://127.0.0.1:50052 \
  --max-concurrency 2
```

A worker requires `--scheduler-endpoint`, `--worker-id`, and
`--advertise-endpoint` together to enable registration.
`NOCTIFORGE_SCHEDULER_ENDPOINT` can supply the scheduler endpoint. The advertised
address is not necessarily the bind address; do not advertise a wildcard address.
See the [worker guide](../worker/README.md) for all worker options.

## Invoke through the scheduler

Import an ABI-compatible WASM function and publish it to the artifact server.
The CLI requires write access to `/var/lib/noctiforge/cli`:

```sh
DIGEST=$(cargo run -p cli -- import ./function.wasm)
cargo run -p cli -- push "$DIGEST" --remote http://127.0.0.1:50051

# Requires grpcurl and uuidgen; e30= is the base64 encoding of {}.
INVOCATION_ID=$(uuidgen)
grpcurl -plaintext -max-time 10 -import-path proto \
  -proto scheduler/v0/scheduler.proto \
  -d '{"digest":"'"$DIGEST"'","invocation":{"payload":"e30=","context":{"invocationId":"'"$INVOCATION_ID"'"}}}' \
  127.0.0.1:50053 noctiforge.scheduler.v0.SchedulerService/Invoke
```

The protocol is defined in
[`proto/scheduler/v0/scheduler.proto`](../../proto/scheduler/v0/scheduler.proto).
No server reflection is enabled. Responses preserve worker output or
function-level problems; output bytes use base64 in Protobuf JSON.
CLI `invoke` still executes locally and does not use this service.
Supply a fresh UUID Invocation ID for each call. Missing/malformed IDs are rejected
before reserving a worker. The scheduler preserves the ID across dispatch and
correlates selected-worker, duration and outcome events. Readiness requires a
live worker, but not spare capacity; registration remains available while
invocation readiness is false. See [observability](../../docs/observability.md).

## Routing and failure behavior

- Selection favors the least relative utilization, with fair ties and atomic
  reservations. Expired and saturated workers are excluded immediately.
- Heartbeats report the existing worker pool's available permits. Reports are
  advisory: direct worker traffic and stale reports can still cause waiting in
  the worker's authoritative pool.
- No compatible online workers returns `UNAVAILABLE`; saturation returns
  `RESOURCE_EXHAUSTED`; invalid input returns `INVALID_ARGUMENT`.
- Forwarding preserves the invocation, metadata, worker statuses, and function
  problems. It uses the shorter of the client deadline and scheduler timeout.
  Calls are **never retried after dispatch**. A lost response or cancellation
  does not prove that the function did not execute.
- Reservations are released on completion, errors, deadlines, and cancellation.
- Re-registering a worker ID replaces its session. Workers reconnect with capped
  backoff and re-register after scheduler restart. Scheduler outages do not stop
  direct worker invocation.
- SIGINT/SIGTERM stop acceptance and drain calls within the configured grace
  period. Registration is in-memory and is lost on restart.

Current limits include a single scheduler, no persistent registry, queues,
autoscaling, named deployments, or exactly-once semantics. Digest-only calls
have no trustworthy runtime hint, so runtime compatibility is deferred to the
worker; heterogeneous fleets may return unsupported-runtime errors.

## Development

```sh
cargo build -p noctiforge-scheduler
cargo test -p scheduler -p noctiforge-scheduler -p noctiforge-worker
```

Tests cover leases, sessions, fair selection, reservations, forwarding,
cancellation, and a real-WASM worker cluster. See the
[workspace cluster guide](../../README.md#dynamic-scheduler) for a two-worker
example, architecture diagram, and recovery checks.
