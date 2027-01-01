# NoctiForge

## Applications

Each application has its own setup, usage, configuration, and development guide:

- [Artifact server](apps/artifact/README.md): store and serve artifact blobs and manifests over gRPC.
- [CLI](apps/cli/README.md): import, publish, invoke locally, and clean artifacts.
- [Scheduler](apps/scheduler/README.md): route invocations across registered workers.
- [Worker](apps/worker/README.md): execute WASM functions through a long-running gRPC service.

## Core releases and compatibility

See [Core releases](docs/core-releases.md) for standalone CLI downloads and
checksum verification, versioned/latest multiarchitecture GHCR service images,
qualification evidence, pinned-source rebuilds and publication recovery. The
interface is documented; a version is not available until its complete gate
actually succeeds and publication finishes.

Use components from the **same Core release**. The protocol namespace `v0` alone
is not a cross-release compatibility guarantee. Gateways/SDKs release
independently and declare their own support; Core does not maintain their
compatibility inventory. No mixed-version operation, migration or rollback
safety is promised. The disposable demo is separate follow-up scope in
`ow1lab/noctiforge-demo`, not part of Core publication.

## CI and release workflows

- **CI** runs on pull requests and pushes to `main`. One native x86-64/ARM64
  matrix runs all workspace, contract and application checks plus portable CLI,
  artifact-image and full Core native smoke. Feature branches are checked through
  PRs, avoiding duplicate push/PR runs; superseded CI runs are cancelled.
- **Release** runs only on `v*` tag pushes: fail-closed version preflight, the same
  native checks, multiarch index assembly and pinned cross-project SDK/HTTP E2E,
  then publication of the exact qualified bytes. Release runs are not cancelled.

Ordinary CI builds internal test candidates but does not assemble release indices,
run cross-project qualification or publish. See the [workflow guide](docs/release-candidates.md).

## Core release version and tag preflight

The authoritative Core release version is `workspace.package.version` in the
root `Cargo.toml`. All Core workspace packages inherit it; Nix package metadata
and executable `--version` reporting consume that same version. To change it,
edit only that field and refresh the generated workspace entries in `Cargo.lock`
with `cargo update --workspace --offline`. Commit both files. Do not set
independent versions in member manifests or Nix expressions.
Gateway and SDK projects release independently and do not need matching versions.

Validate a proposed tag before any release preparation or publication:

```sh
nix run .#release-preflight -- v0.1.0
```

The command accepts exactly one canonical stable tag, `vMAJOR.MINOR.PATCH`, whose
numeric version equals the authoritative Core version. Leading zeros, prerelease
and build suffixes, `refs/tags/` prefixes, mismatches and missing/extra arguments
are rejected with a diagnostic and nonzero exit. Pass the tag name, not a Git ref.
The preflight needs no GitHub or registry credentials and only validates: it does
not create tags, upload outputs, or publish anything. Nix may need network access
to realize its pinned build inputs; acquisition failures are not validation success.

The release-version check observes the four built executables and their package
metadata; the preflight check exercises acceptance and rejection without
publication credentials. Both are included in the existing native CI checks on
Linux x86-64 and ARM64. For a local x86-64 check:

```sh
nix build --no-link .#checks.x86_64-linux.release-version .#checks.x86_64-linux.release-preflight
nix flake check --all-systems --no-build
```

Standalone Linux x86-64 and ARM64 CLI candidate archives, checksum verification,
rebuild commands, and clean native checks are documented in the
[CLI archive guide](docs/cli-archives.md). The [Release workflow](docs/release-candidates.md)
qualifies those exact bytes before its tag-only publication step can run.

## Local invocation and artifact caching

The CLI stores artifacts in `/var/lib/noctiforge/cli` (the current user needs
write access). Invocation always runs locally through the worker and WASM runtime.
An optional remote endpoint is used only to retrieve missing artifacts, which
are verified and cached locally for subsequent offline invocation.

```sh
cargo run -p cli -- import ./function.wasm
cargo run -p cli -- push <digest> --remote https://artifact.example.com
cargo run -p cli -- clean --dry-run
cargo run -p cli -- clean
cargo run -p cli -- invoke <digest> '{}' --remote https://artifact.example.com
# After caching, no server is needed:
cargo run -p cli -- invoke <digest> '{}'
```

Both `invoke` and `push` accept `NOCTIFORGE_ARTIFACT_ENDPOINT` instead of
`--remote`; an explicit flag takes precedence. HTTP endpoints can be used for
local development, for example `http://127.0.0.1:50051`. HTTPS uses native
certificate roots and verifies the server certificate.

## Shared execution resource policy

Local CLI, direct Worker, and scheduler-forwarded invocations share bounded
artifact preparation, guest memory/table limits, independent phase time/fuel
allowances, and complete request/response caps. Artifact authors can supply
optional declarations with `import --manifest-template artifact.yaml`; operators
configure defaults and hard ceilings with `--resource-policy worker-policy.yaml`
on CLI invocation or Worker startup. See [resource policy](docs/resource-policy.md)
for exact YAML fields, defaults, failure mappings, validation commands, and
in-process isolation limitations.

## Atomic artifact publication

Local `import` and remote `push` publish a manifest and its referenced blob
all-or-nothing. The manifest's existing `schema_version` controls acceptance;
currently version 1 is supported. Optional resource declarations participate in
the manifest digest; omitting them preserves the established representation.
The artifact protobuf namespace remains `v0`, but uploads now use a single
`Publish` operation: upgrade the CLI and artifact server together. The old
separate remote upload operations are no longer available.

Publications and read-through cache entries are committed durably in SQLite under
`publication/artifacts.sqlite3` inside the repository root. Incomplete transaction
data is not visible; SQLite rolls it back on failure or recovery after a restart.
Cache population remains independent from complete-artifact publication: a blob
can be cached before its manifest.

**0.1.0 compatibility break:** old loose-file `blob/` and `manifest/` entries are
ignored. There is no migration, importer, or read fallback. Normal operations do
not delete those files, but local-only artifacts stored there are no longer
accessible through the application; re-create them or fetch them from a remote.
Existing SQLite publications remain usable without migration. Explicit `clean`
still removes both SQLite storage and old loose files.

Content reads verify digest integrity. Corrupt entries produce an integrity error,
not a cache miss, even when a remote is available. Retrying a write accepts
identical existing content but rejects corruption or conflicts without overwriting
or automatically repairing it. Missing entries can still be fetched and cached
for offline use. Existing orphan blobs are not automatically deleted.

A lost response can mean publication committed but confirmation was lost. The CLI
reports an **unknown publication outcome**; retry the same digest to confirm or
complete publication without duplicating it. A confirmed publication survives
restart or machine crash provided the filesystem honors durable writes. Back up
an active database using SQLite-aware tooling or stop all repository users first;
copying database files while a transaction is running is not a consistent backup.

Run one artifact-server process per storage directory; multiple workers and CLI
clients share that server. Artifact endpoints have **no authentication or
authorization** and must remain on a trusted network. Shared artifact storage does
not imply shared worker caches or remote execution by the CLI.

## Worker gRPC service

Run `cargo run -p noctiforge-worker -- --storage-path ./worker-artifacts` to expose
local worker execution at `127.0.0.1:50052`. The service shares the existing worker
core, artifact resolver and runtime instance pool; it does not change local CLI
invocation. See [the worker guide](apps/worker/README.md) for all configuration
flags, a working grpcurl example, remote artifact resolution and shutdown behavior.

## Dynamic scheduler

The optional scheduler routes digest-addressed invocations without executing
functions or fetching artifacts. Registration is intended for a **trusted internal
network only**: the plaintext registration and invocation endpoints have no
authentication. Do not expose them publicly.

```mermaid
flowchart TD
    C["gRPC clients / future HTTP or cron adapters"] -->|"digest + invocation + metadata"| S[Scheduler service]
    S --> R["In-memory worker registry<br/>sessions, heartbeat deadlines, capacity"]
    R --> L["Least relative utilization<br/>fair ties + atomic reservation"]
    L -->|"forward once, reuse connection"| W1[Worker 1]
    L -->|"forward once, reuse connection"| W2[Worker 2]
    W1 -.->|"register / heartbeat / deregister"| R
    W2 -.->|"register / heartbeat / deregister"| R
    W1 --> P1["Existing instance pool + WASM runtime"]
    W2 --> P2["Existing instance pool + WASM runtime"]
    W1 --> A1["Artifact resolver + local cache"]
    W2 --> A2["Artifact resolver + local cache"]
    A1 -->|"cache miss only"| A[Artifact server]
    A2 -->|"cache miss only"| A
    W1 -->|"unchanged result or function problem"| S
    W2 -->|"unchanged result or function problem"| S
    S -->|"release reservation and return response"| C
```

### Minimal local cluster

Use separate terminals, from the workspace root. Configuration follows the
existing Clap flags, not TOML. First start the artifact server and scheduler:

```sh
# Terminal 1
cargo run -p artifact -- --storage-path ./cluster/artifacts
# Terminal 2
cargo run -p noctiforge-scheduler -- --listen 127.0.0.1:50053
# Terminal 3
cargo run -p noctiforge-worker -- --listen 127.0.0.1:50052 \
  --storage-path ./cluster/worker-1 --remote http://127.0.0.1:50051 \
  --scheduler-endpoint http://127.0.0.1:50053 --worker-id worker-1 \
  --advertise-endpoint http://127.0.0.1:50052 --max-concurrency 2
# Terminal 4
cargo run -p noctiforge-worker -- --listen 127.0.0.1:50054 \
  --storage-path ./cluster/worker-2 --remote http://127.0.0.1:50051 \
  --scheduler-endpoint http://127.0.0.1:50053 --worker-id worker-2 \
  --advertise-endpoint http://127.0.0.1:50054 --max-concurrency 2 \
  --health-listen 127.0.0.1:51054
```

Import an ABI-compatible WASM function and publish its manifest and blob:

```sh
cargo run -p cli -- import ./function.wasm
DIGEST='<manifest digest printed by import>'
cargo run -p cli -- push "$DIGEST" --remote http://127.0.0.1:50051
# Requires grpcurl and uuidgen. Protobuf JSON bytes are base64: e30= is {}.
INVOCATION_ID=$(uuidgen)
grpcurl -plaintext -max-time 10 -import-path proto \
  -proto scheduler/v0/scheduler.proto \
  -d '{"digest":"'"$DIGEST"'","invocation":{"payload":"e30=","context":{"invocationId":"'"$INVOCATION_ID"'"}}}' \
  127.0.0.1:50053 noctiforge.scheduler.v0.SchedulerService/Invoke
```

Repeat requests or run them in parallel to exercise balancing. Direct worker
invocation on ports 50052/50054 still works, and CLI `invoke` still executes locally
without requiring a scheduler. The scheduler reuses the existing invocation
messages and worker client; there is no server reflection.
Use a fresh UUID Invocation ID for each request; Core requires and preserves it,
while CLI `invoke` generates one automatically. Core JSON logs correlate system
operations and guest prints by that ID. Loopback HTTP `/healthz` and `/readyz`
provide independent liveness/readiness checks; see
[observability](docs/observability.md) for ports, semantics and log-safety details.

### Selection, leases, and capacity

- Each worker ID has one session identifier. Replacement registration invalidates
  old heartbeats, deregistrations, and reservation completions. Worker IDs must
  be unique within the cluster. Heartbeat expiration uses monotonic time.
- Workers report available permits from their existing execution semaphore every
  five seconds by default. Registration advertises the scheduler lease timeout;
  workers shorten their heartbeat interval to at most one third of that timeout.
- Selection and reservation happen under one short registry lock, never during
  network I/O. Utilization is `max(maximum - reported_available, reservations) /
  maximum`, avoiding double-counting calls already reflected in heartbeats.
  Equal-utilization workers are chosen least-recently selected first.
- Scheduler-owned reservations cannot exceed registered maximum concurrency.
  Reports remain advisory: direct traffic and stale reports can still cause
  waiting in the worker's authoritative pool. There is no second instance pool.
- Expired and saturated workers are excluded immediately during selection.
  The cleanup timer also removes expired records. With no compatible online
  workers the scheduler returns `UNAVAILABLE`; saturation returns
  `RESOURCE_EXHAUSTED`. Invalid input returns `INVALID_ARGUMENT`.
- Reservations are released on success, error, deadline, and cancellation.
  Forwarding preserves digest, payload, context, gRPC metadata, worker statuses,
  and function-level problems, using the shorter of the client deadline and
  scheduler timeout. Calls are **never retried after dispatch**; cancellation or
  a lost response does not imply the function did not execute.
- Worker connection attempts/RPCs are bounded. Failure backoff grows from one to
  thirty seconds; attempts continue while the worker runs. An unknown session
  triggers re-registration, including after scheduler restart. Scheduler outages
  never stop direct worker execution.
- SIGINT/SIGTERM stop acceptance and drain calls within a bounded grace period.
  Workers stop/join their registration task and attempt bounded deregistration.
  Scheduler cleanup runs in its server loop and ends with it.

Scheduler flags: `--listen` (127.0.0.1:50053),
`--heartbeat-timeout-seconds` (15), `--cleanup-interval-seconds` (5),
`--invocation-timeout-seconds` (30), `--shutdown-timeout-seconds` (30).
Timer values must be positive. Worker registration is enabled only with
`--scheduler-endpoint` (or `NOCTIFORGE_SCHEDULER_ENDPOINT`), `--worker-id`, and
`--advertise-endpoint`; the advertised URL must be reachable by the scheduler
and may differ from the listen address. `--heartbeat-interval-seconds` defaults
to 5. Use `RUST_LOG=debug` for diagnostics.

To test expiration, abruptly stop a worker and wait over 15 seconds; it will no
longer be selected. To test recovery, restart the scheduler while workers remain
running; they will reconnect and re-register automatically. To test cached
execution, invoke on both workers, stop the artifact server, and invoke again.

**Current limits:** single scheduler, in-memory registration only; no queues,
deployment/name/route registry, locality, autoscaling, or exactly-once semantics.
Digest-only calls contain no trustworthy runtime hint, so runtime compatibility
is deferred to the worker rather than assuming every worker supports every
runtime. The core supports runtime filtering when a caller knows the runtime;
heterogeneous fleets may return unsupported-runtime errors until trustworthy
runtime metadata becomes available. Registration is not an authentication token.

Tests include deterministic lease expiry, session isolation, fair utilization,
concurrent reservations, forwarding failures/problems, timeouts/cancellation,
and a real-WASM two-worker cluster that re-registers after scheduler restart:

```sh
cargo test -p scheduler -p noctiforge-scheduler -p noctiforge-worker
cargo test -p cli
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
```

## Cleaning local storage

`clean` asks for confirmation before removing local blobs, manifests, and
transactional publication storage.
`clean --yes` skips confirmation; `clean --dry-run` reports eligible files and
logical file bytes without deleting anything. Cleanup preserves the repository
root and unrelated files, never follows artifact symlinks, and never contacts or
modifies the remote repository. Actual disk space reclaimed may differ from
logical file size because of filesystem allocation and hard links.

**Warning:** locally imported artifacts that have not been pushed remotely may
be permanently lost. Stop all users of the local repository before cleanup; do
not run it concurrently with imports, publication, invocation, or an artifact
server using that directory.