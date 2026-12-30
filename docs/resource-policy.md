# Artifact and Worker resource policy

Every local CLI invocation, direct Worker API/gRPC call, and scheduler-forwarded
call uses the same immutable Worker policy. Resource declarations are allowances,
not reservations. The scheduler does not advertise or compare Worker ceilings:
it can select an incompatible Worker even when another Worker would succeed.
It forwards once and never retries guest execution, including after an ambiguous
transport failure, timeout, or resource failure.

## Authoring an artifact

Create a human-edited YAML template, for example `artifact.yaml`:

```yaml
resources:
  memory_bytes: 67108864
  handler_timeout_ms: 30000
  handler_fuel: 10000000
  response_bytes: 1048576
```

```sh
cargo run -p cli -- import ./function.wasm --manifest-template ./artifact.yaml
cargo run -p cli -- push <printed-manifest-digest> --remote http://127.0.0.1:50051
```

The template is not the published manifest. Import derives/replaces
`schema_version: 1`, `runtime: wasm`, and the complete `main` descriptor (digest,
stored compressed size, media type). It leaves the source template unchanged and
publishes the complete artifact **locally only**. Push is separate and publishes
manifest plus blob atomically in the destination SQLite repository. No loose-file
fallback or schema migration is introduced.

Each `resources` field is optional. Omit a field to use the corresponding Worker
default; omit `resources` entirely for the established no-declarations canonical
representation and identity. Recognized values must be positive integers, not
strings, zero, negative, null, fractional, or overflowing values. Byte lengths
must fit the WASM32 ABI. A Worker rejects declarations above its ceiling rather
than clamping them. Changing declarations and reimporting creates a new artifact
identity. Invoking or changing Worker policy never edits an artifact manifest.

## Operator YAML configuration

Pass `--resource-policy ./worker-policy.yaml` to either
`cargo run -p noctiforge-worker -- ...` or
`cargo run -p cli -- invoke <digest> '{}' ...`. Omission uses all built-in defaults.
Rust callers use `Worker::with_policy(pool, repository, WorkerPolicy)`.

The following is a complete example of the built-in policy. Every field can be
independently omitted. Unknown fields, invalid numeric values, zero finite
budgets, unrepresentable values, and defaults above hard ceilings are rejected
at construction; there is no live reconfiguration or caller-owned override.

```yaml
defaults:
  memory_bytes: 67108864
  handler_timeout_ms: 30000
  handler_fuel: 10000000
  response_bytes: 1048576
ceilings:
  memory_bytes: 268435456
  handler_timeout_ms: 30000
  handler_fuel: 100000000
  response_bytes: 16777216
manifest_bytes: 65536
blob_bytes: 16777216
module_bytes: 67108864
request_bytes: 1048576
guest_log_bytes: 65536
guest_log_record_bytes: 8192
table_elements: 100000
preparation_concurrency: 2
startup_concurrency: 2
admission_timeout_ms: 10000
startup_timeout_ms: 10000
startup_fuel: 50000000
allocation_timeout_ms: 1000
allocation_fuel: 1000000
deallocation_timeout_ms: 1000
deallocation_fuel: 1000000
```

Only the four fields under `defaults`/`ceilings` are artifact-requestable. All
other fields are Worker-only protections. Durations use integer milliseconds;
byte lengths use bytes, not MiB strings. Fuel is Wasmtime accounting, not elapsed
milliseconds or a portable CPU-instruction guarantee. The equal initial handler
time default and ceiling are intentional and both configurable.

Guest stdout/stderr shares one `guest_log_bytes` allowance per invocation, with
`guest_log_record_bytes` bounding each captured text record. These are operator-only
limits; exceeding them truncates logging, not execution. See
[observability](observability.md) for correlation, classification and sensitive
guest-content handling.

Existing execution-concurrency, idle-count and idle-expiry flags remain separate.
Zero idle retention keeps its existing meaning. Preparation and startup gates do
not create execution capacity; cold startup also requires the authoritative pool
execution permit. Capacity waiting consumes a cumulative admission allowance
across all three gates, not a fresh allowance at each gate. Blocking jobs retain
permits until their actual completion, even if an awaiting request is cancelled.

## Separate phases

| Phase | Built-in time allowance | Built-in fuel |
| --- | --- | --- |
| Each logical manifest/blob download | At most 3 attempts: 1s, 3s, 5s | n/a |
| Cumulative admission waiting | 10s | n/a |
| Cold compilation, instantiation, start, reactor initialization, ABI validation | 10s | 50,000,000 |
| Each allocation call | 1s | 1,000,000 |
| Guest handler only | Effective declaration/default, initially 30s | Initially 10,000,000 |
| Each deallocation call | 1s | 1,000,000 |

Transient download timeouts and temporary remote unavailability can retry, without
extra backoff. Three attempts means three total, not three retries. Manifest and
blob have independent sequences (up to 18s combined). Missing, corrupt,
malformed, oversized, and invalid compressed content fail without retries.
Local-first/offline cache behavior and missing-only fallback remain intact.

Downloads, decompression, capacity waiting, startup, host request encoding, and
host response processing do not consume handler time or fuel. Warm reuse skips
startup and receives fresh fuel for every phase; unused fuel never accumulates.
Caller cancellation/shutdown and any earlier caller or scheduler deadline remain
outer boundaries. The scheduler's existing overall invocation timeout is **not**
increased to the sum of Worker phase allowances.

## Enforced boundaries and limitations

Stored manifests/blobs are bounded at repository reads, including read-through
cache resolution, before whole-content copies/parsing. Both the stored blob and
decoded module caps apply to raw WASM. Zstd decoding is incremental and bounded,
including concatenated frames. Whole protobuf request envelopes include context;
response envelopes include output or Problem details. Requests are checked before
encoding; guest-reported responses are checked before host copying.

Stores enforce a single nonshared linear memory and at most one table (initial
size and growth), before instantiation and throughout idle retention. Threads,
shared memory, WASM GC, memory64, and typed/non-nullable function references are
unsupported. Ordinary nullable `funcref` tables remain supported. Failed/limited/timed-out instances are
discarded rather than returned to idle storage.

These are **not hard aggregate process-memory/RSS or CPU isolation**. Runtime
metadata, compiled code, host buffers, stack/virtual-address reservations,
concurrent and retained instances still contribute to process footprint.
Already-running blocking compilation/decompression cannot be forcibly terminated;
it retains admission until completion. Use OS/process isolation for stronger
requirements. Scheduler transport caps are not a replacement for Worker policy;
the scheduler currently permits large transport messages to preserve configurable
Worker limits. Broad gateway/transport hardening is separate work (#30).

## Public failures

CLI messages use the same category names as gRPC. Public messages identify the
resource or failed phase without exposing guest diagnostics, credentials or
storage paths; operator logs contain diagnostics.

| Failure | Public category |
| --- | --- |
| Declaration exceeds Worker hard ceiling; unsupported runtime/features | `FAILED_PRECONDITION` |
| Artifact/request/response size; guest memory/table/fuel exhaustion | `RESOURCE_EXHAUSTED` |
| Admission/download/startup/allocation/handler/deallocation timeout | `DEADLINE_EXCEEDED` |
| Malformed manifest or resource declaration/policy | `INVALID_ARGUMENT` |
| Missing artifact | `NOT_FOUND` |
| Required artifact service temporarily unavailable; shutdown | `UNAVAILABLE` |
| Ordinary guest trap or malformed guest response | Sanitized existing `INTERNAL` |

An artifact Problem is a successful protocol response, not a transport failure;
its complete encoded envelope is still subject to the response allowance.

## Executable validation

From the repository root with its Rust toolchain/development environment:

```sh
cargo check --workspace --all-targets
cargo test -p cli
cargo test -p noctiforge-worker
cargo test -p noctiforge-scheduler
cargo test -p worker
cargo test -p runtime-wasm
cargo test --workspace
```

The public Worker seam is primary; repository publication/read APIs, runtime
start/invoke, CLI command workflows, and direct/scheduler gRPC supplement it.
Real SDK-built guest integration tests require the WASM target/tooling documented
in `runtime/wasm/README.md`.
