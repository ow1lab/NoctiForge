# Artifact-server OCI candidates

These are **local candidates**, not official registry releases. Building or
passing this smoke check does not publish tags, advance `latest`, or establish
full distributed E2E qualification. No registry credentials are required.

## Build and identify

Use the committed source and `flake.lock`; the Core version comes from
`[workspace.package].version` in `Cargo.toml`, just as for existing Nix packages.
On the corresponding **native Linux host**:

```sh
# x86-64 host
nix build --no-update-lock-file .#packages.x86_64-linux.noctiforge-artifact-image \
  --out-link result-artifact-image
# ARM64 host (instead)
nix build --no-update-lock-file .#packages.aarch64-linux.noctiforge-artifact-image \
  --out-link result-artifact-image
```

The output directory contains:

- `image.tar`: an OCI image-layout archive, including the service's Nix runtime
  closure. The host/container runtime does not need Nix installed.
- `manifest.json`: the exact OCI image manifest bytes.
- `candidate.json`: service, authoritative version, Nix system, OCI OS and
  architecture, local reference, OCI manifest digest, config digest, and archive
  SHA-256. `amd64` corresponds to `x86_64-linux`; `arm64` to `aarch64-linux`.

Keep these files, the source commit, and native smoke evidence together. The
manifest digest is the per-architecture identity for later index assembly and
promotion; the config ID alone is **not** a registry manifest digest. Do not
rebuild/substitute the image between qualification and promotion. Candidates for
both architectures are separate outputs, not yet a multi-architecture index.

## Load and run privately

An OCI archive is not necessarily accepted by `docker load` on every Docker
storage backend. Use `skopeo` to import the actual candidate into a local Docker
daemon (the pinned smoke app supplies this tool automatically). With `skopeo`,
`jq`, and Docker available:

```sh
IMAGE=$(jq -r .reference result-artifact-image/candidate.json)
skopeo copy --insecure-policy \
  "oci-archive:$(realpath result-artifact-image)/image.tar" "docker-daemon:$IMAGE"
docker network create --internal noctiforge-private
mkdir -p ./artifact-state
# Image defaults to UID/GID 65532; grant it access to this directory only.
# Use an administrator or suitable ownership/ACLs if chown requires privileges.
sudo chown 65532:65532 ./artifact-state

docker run --detach --name noctiforge-artifact \
  --network noctiforge-private --read-only --cap-drop=ALL \
  --mount "type=bind,src=$(realpath ./artifact-state),dst=/data" \
  "$IMAGE" --listen 0.0.0.0:50051 --storage-path /data \
  --health-listen 127.0.0.1:51051

docker exec noctiforge-artifact /bin/curl --fail --silent \
  http://127.0.0.1:51051/readyz
```

`skopeo --insecure-policy` permits this locally built unsigned archive; it does
not fetch an external image, disable network TLS, or authenticate remote
content. Docker may represent the imported image using a different transport
manifest. Verify its image ID equals `candidate.json.configDigest`; promote
from the **original OCI archive**, preserving its manifest and layer bytes,
not from a new Docker export.

Only trusted clients on `noctiforge-private` should connect to
`http://noctiforge-artifact:50051`. No port is published above. If a local client
needs host access, create an ordinary owned bridge instead (omit `--internal`)
and bind only loopback, e.g. `--publish 127.0.0.1:50051:50051`. Internal bridges
can suppress host port publication, as observed with Docker daemon 28.0.4.
An ordinary bridge permits outbound traffic; it is not egress isolation. Keep
membership limited to trusted clients and never publish on a wildcard address.
The service remains plaintext and unauthenticated: do not expose it publicly.
The HTTP health/readiness listener **remains loopback-only inside the
container**. Probe with `docker exec`, not a public port or a wildcard health
bind. There is no reflection dependency or replacement readiness endpoint.

The image entrypoint is the actual artifact-server binary. All existing flags,
defaults, limit checks and shutdown behavior remain unchanged; pass explicit
service binds as above because the default gRPC listener is also loopback.
`--help` is available via `docker run --rm "$IMAGE" --help`. Run one
artifact-server process per storage directory. Keep publisher/CLI/Worker caches
separate. `/data` must be a writable local filesystem outside `/nix/store`
with SQLite locking/synchronization semantics. The image root can stay read-only.

Artifact publication still uses one SQLite transaction, only supported Manifest
schema versions are accepted, and missing/corrupt content is not imported from
legacy loose files. See the [artifact-server guide](../apps/artifact/README.md)
for the public Publish/GetManifest/GetBlob interface and storage precautions.
To stop, `docker stop noctiforge-artifact`; retain the whole state directory for
subsequent runs. Never edit its SQLite files while the service owns it.

## Native qualification

Docker daemon access is required, not just an installed client. Run on the same
native architecture as the candidate, with a new writable results directory:

```sh
nix run --no-update-lock-file .#artifact-image-smoke -- \
  --image ./result-artifact-image --results-dir /tmp/artifact-image-smoke-1
```

This public seam imports those exact OCI bytes, verifies archive/manifest/config
identity and native architecture, then runs the real image as an unprivileged
user with a read-only root and isolated writable storage on an owned bridge
network. RPC is published only to a dynamically allocated **host loopback** port;
health stays on container loopback. This is a private trusted-client boundary,
not egress isolation. It probes existing `/readyz` and `/healthz` **inside** the container,
publishes a known Artifact using the checked-in gRPC schema, retries publication,
and retrieves both Manifest and blob with matching expected SHA-256 digests and
bytes. It checks unsupported-schema rejection leaves neither new object
readable, preserves the existing publication, verifies retrieval after restart
of the sole storage owner, and checks startup fails with read-only storage.
Broken startup, readiness timeout, publication/retrieval/digest failure, or
unwritable storage blocks success. Help output is not qualification.

`result.json` retains candidate identities, coverage, outcome/stage, and error
when present. `commands.log` and container logs retain diagnostics. Owned
containers, image alias, and network are removed on exit; isolated storage is
retained with evidence. Use a disposable results directory: the service writes
as UID 65532, so later removing its nested state may need administrator help.
An inaccessible daemon or wrong native host is a failed environment prerequisite,
not a skipped/passing qualification. An image build alone is not smoke evidence.

The command-boundary regression can run without Docker:

```sh
python3 -m unittest discover -s nix/tests -p test_artifact_image_smoke.py -v
```

It invokes the public smoke CLI with Docker/Skopeo doubles modeled on the retained
native port-publication failure, then deliberately stops at loopback readiness.
It is only a harness regression, **not** image, Docker networking, or RPC
qualification; both native real-image smoke runs above must still pass.

The shared native matrix in **CI** and **Release** runs this seam on native
x86-64 and ARM64 hosted runners and retains the exact OCI test candidates and
evidence as Actions artifacts. Native jobs have no registry-write permission.
Both Release native results are required for its later qualification gate;
ordinary CI never assembles release indices or runs cross-project qualification.
Native ARM smoke is not full ARM E2E coverage. Full x86-64 SDK/HTTP qualification
remains with the E2E project and is invoked only by the version-tag Release workflow.

`nix/service-image.nix` is the shared packaging seam for other Core services:
it packages the existing application closure, version labels and unprivileged
entrypoint, and produces the same OCI identity metadata. Service-specific
networking, writable directories and readiness semantics belong in their own
real-service checks, not in new runtime defaults.
