# Worker, scheduler and artifact-server OCI candidates

These are **local candidates**, not official releases. Core owns these three
services and the standalone CLI, not an HTTP gateway, SDK release set, Compose
demo, or production deployment orchestrator. Nothing here publishes images or
advances release tags. Use components from the same Core release; the protocol's
`v0` namespace alone does not promise mixed-release compatibility.

## Build the pinned candidates

Use the committed source and `flake.lock`, on the corresponding native Linux
host with a **local Docker daemon**. Select `x86_64-linux` or `aarch64-linux`:

```sh
SYSTEM=x86_64-linux # aarch64-linux on a native ARM64 host
for service in artifact scheduler worker; do
  nix build --no-update-lock-file ".#packages.$SYSTEM.noctiforge-$service-image" \
    --out-link "result-$service-image"
done
nix build --no-update-lock-file ".#packages.$SYSTEM.noctiforge-cli-archive" \
  --out-link result-cli-archive
```

All service images use the shared `nix/service-image.nix` packaging seam, existing
application closures and authoritative `Cargo.toml` workspace version. Each
output has `image.tar` (OCI archive), `manifest.json` and `candidate.json` with
service/version/system, Linux architecture, archive SHA-256, OCI manifest digest
and config digest. See the [artifact image guide](artifact-image-candidates.md)
for the identity contract and [CLI guide](cli-archives.md) for the downloadable
archive layout. Keep the original bytes, metadata, source revision and check
results together. These are per-architecture outputs, not a multiarch index;
subsequent qualification/promotion must not rebuild them or export replacement
bytes from Docker.

## Run the exact candidates through public interfaces

```sh
nix run --no-update-lock-file .#core-image-smoke -- \
  --artifact-image ./result-artifact-image \
  --scheduler-image ./result-scheduler-image \
  --worker-image ./result-worker-image \
  --cli-archive ./result-cli-archive \
  --results-dir /tmp/core-image-smoke-1
```

The results directory must be new. This is a disposable native packaging smoke,
not another production deployment command or full cross-project E2E harness.
It consumes the actual CLI archive and three actual OCI candidates without
building/substituting executables. It checks matching versions/native platform,
archive and manifest digests, and loaded Docker config identity. It then:

1. Starts the real artifact server and scheduler on a run-owned internal bridge,
   with read-only image roots, UID/GID 65532 and no published ports. The native
   Linux host accesses the bridge's private IPs using the public gRPC interfaces;
   Docker Desktop, remote daemons and emulation are not supported by this check.
2. Probes `/healthz` and `/readyz` inside the containers. The scheduler must be
   live but return HTTP 503 readiness before a Worker registers.
3. Extracts the exact CLI candidate, imports the checked-in executable
   `nix/tests/fixtures/ok.wasm` (SDK ABI, returns literal `ok`), and publishes it
   through CLI `push` to the artifact server. Publisher state is a disposable
   host directory **never mounted into any service**.
4. Starts the real Worker with its own fresh, initially empty `/data` tmpfs,
   independent of the artifact server's separate `/data` tmpfs and publisher
   state. Its only artifact source is `http://artifact:50051`. It advertises
   `http://worker:50052`, reachable by the scheduler through private network DNS,
   not a loopback or wildcard endpoint. No Worker port is exposed to the host.
5. Waits for Worker readiness and scheduler registration/readiness, then makes
   one scheduler `Invoke` call with a fresh Invocation ID. The response must have
   only `output`, decoding to **exactly the two bytes `ok`**. This proves actual
   scheduling/forwarding and cold artifact retrieval, not just listening ports
   or registration log messages. Invocation is never retried by the smoke.
6. Stops the artifact server and invokes through the scheduler again, expecting
   exactly `ok` from the independent Worker cache. The test sets
   `--max-idle-instances 0` so a retained guest instance cannot explain success.
   This checks offline resolution, not cache durability across container restarts
   (the smoke's tmpfs is intentionally disposable).

Startup/registration each have 60-second readiness deadlines, RPCs have explicit
client deadlines and outer subprocess timeouts, and every tool invocation is
bounded. `result.json` retains candidate identities, stage/status, Invocation IDs,
Manifest digest and exact successful responses; `commands.log`, response JSON,
container logs and inspection records retain diagnostics. On success, exception,
or SIGINT/SIGTERM, cleanup removes owned containers (including their tmpfs state),
network, temporary image aliases, extracted CLI and publisher state. Evidence and
input candidates remain. Cleanup errors fail the check. Forced process/host
termination cannot guarantee cleanup; resource names use a unique
`noctiforge-core-smoke-` prefix for recovery.

Wrong architecture, inaccessible Docker, dependency realization failures, startup
errors, missing registration, timeout or wrong invocation output are **failures**,
not skipped/successful qualification. No fake service, source-binary fallback,
reflection or log-based success test is used. Image build/help success alone is
not runtime evidence.

The shared native matrix in **CI** and **Release** runs this seam on native
x86-64 and ARM64 hosted runners and retains exact test candidates, source revision
and diagnostics even on failure. Native jobs have no registry-write permission.
Both Release native jobs must pass for its subsequent release qualification;
ordinary CI does not qualify releases. ARM native Core smoke is not full ARM
cross-project E2E. Full x86-64 gateway/SDK qualification belongs to the E2E project
and runs only in the version-tag Release workflow.

## Complete version-tag preparation

The tag-only [Release workflow](release-candidates.md) consumes its own native
outputs, verifies both architecture results, assembles byte-preserving local OCI
indices, and invokes the pinned E2E public API. Qualification retains promotion
inputs with read-only permissions; only its separately gated publication job may
publish. There are no separate CLI or image workflows.

## Full x86-64 release-output qualification boundary

Core #49 extends the existing E2E public command with
`--core-candidate candidate.json`. The [E2E-owned input/result contract](https://github.com/ow1lab/noctiforge-e2e/blob/ca8749ffed386b1ebd9fb1bcb5624a750403c503/docs/core-candidate-qualification.md)
and [draft E2E PR #8](https://github.com/ow1lab/noctiforge-e2e/pull/8) describe the
implementation at harness commit `ca8749ffed386b1ebd9fb1bcb5624a750403c503`.
The descriptor binds a full Core source SHA/version to the original x86-64 CLI
archive SHA-256 and each service's OCI archive SHA-256/manifest digest, using
transported candidate directories from the build commands above. Keep the
metadata/checksum files intact. The harness verifies private copies before use;
it never rebuilds/substitutes Core executables or re-exports image bytes.

E2E owns SDK/gateway selections, their locked builds and detailed provenance.
Core supplies only its candidate descriptor and consumes `result.json`: require
`status: passed`, exact matching `core_candidate` and `verified_candidates`,
`coverage: x86_64-linux-sdk-http`, harness identity and a retained result/run
reference. Both `application` and `environment/dependency` failures block
promotion. Do not copy service orchestration or extension selections into Core.
An unrelated successful source-only run cannot qualify release candidates.

The local run at this E2E commit verified the retained #46–48 candidate identities
for Core `16a3b47cec914540c8703b44029949f9cdeceb6b`, then **failed** at the Docker
environment prerequisite (Unix-socket permission denied); no services started,
and cleanup completed. Public subprocess success/failure contract tests use
external command doubles and are not real qualification. A successful real
SDK-to-HTTP candidate run on a Docker-capable x86-64 host is still required.
This boundary pointer is not a dependency pin, publication gate, release, or
claim of ARM64 full E2E/rollout/rollback/offline-cache coverage.

## Operator example: private networking and persistent isolated storage

With Docker, `skopeo` and `jq` available, import each candidate without fetching
external images. Run this from the build directory:

```sh
for service in artifact scheduler worker; do
  candidate=$(realpath "result-$service-image")
  image=$(jq -r .reference "$candidate/candidate.json")
  skopeo copy --insecure-policy "oci-archive:$candidate/image.tar" "docker-daemon:$image"
done
ARTIFACT=$(jq -r .reference result-artifact-image/candidate.json)
SCHEDULER=$(jq -r .reference result-scheduler-image/candidate.json)
WORKER=$(jq -r .reference result-worker-image/candidate.json)
docker network create --internal noctiforge-private
mkdir -p state/artifact state/worker state/publisher
# Grant service UID access only to its own state (or use suitable ACLs).
sudo chown 65532:65532 state/artifact state/worker

docker run -d --name noctiforge-artifact --network noctiforge-private \
  --network-alias artifact --read-only --cap-drop=ALL \
  --mount "type=bind,src=$(realpath state/artifact),dst=/data" \
  "$ARTIFACT" --listen 0.0.0.0:50051 --storage-path /data \
  --health-listen 127.0.0.1:51051
docker run -d --name noctiforge-scheduler --network noctiforge-private \
  --network-alias scheduler --read-only --cap-drop=ALL \
  "$SCHEDULER" --listen 0.0.0.0:50053 --health-listen 127.0.0.1:51053
docker run -d --name noctiforge-worker --network noctiforge-private \
  --network-alias worker --read-only --cap-drop=ALL \
  --mount "type=bind,src=$(realpath state/worker),dst=/data" \
  "$WORKER" --listen 0.0.0.0:50052 --storage-path /data \
  --health-listen 127.0.0.1:51052 --remote http://artifact:50051 \
  --scheduler-endpoint http://scheduler:50053 --worker-id worker-1 \
  --advertise-endpoint http://worker:50052

docker exec noctiforge-scheduler /bin/curl --fail --silent \
  http://127.0.0.1:51053/readyz
```

Keep health listeners loopback-only **inside** each container; use `docker exec`
for probes rather than weakening their bind restrictions. Keep gRPC on trusted
private networks: services remain plaintext and unauthenticated. No host ports
are needed. On native Linux with a local daemon, obtain a private bridge address
using `docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}'
noctiforge-artifact` (similarly for the scheduler). Use it with CLI `push` or
`grpcurl` as documented in the [scheduler guide](../apps/scheduler/README.md).
Use `--storage-path "$(realpath state/publisher)"` for the CLI; never share the
server or Worker directory with the publisher.

The scheduler has no writable persistent state. Run only one artifact-server
process per publication directory; each Worker needs its own writable local
cache outside `/nix/store`, with SQLite locking/synchronization support. Preserve
whole directories and never edit SQLite files while owned by services. These
images change no service flags, defaults, Worker limits, offline-cache behavior,
health semantics, authentication or execution backend. Operator policies still
use `--resource-policy` with a read-only bind-mounted YAML; see
[resource policy](resource-policy.md) for ceilings and phase bounds.

Stop with `docker stop noctiforge-worker noctiforge-scheduler noctiforge-artifact`,
then `docker rm` those names and `docker network rm noctiforge-private`. The
operator's persistent state remains; remove it only intentionally while all
owners are stopped. This example does not provision production deployment,
gateway ownership or a Compose demo.
