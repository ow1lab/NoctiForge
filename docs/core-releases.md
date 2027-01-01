# Core releases

Core is one release unit: the standalone CLI and the artifact server, scheduler,
and Worker. Use **components from the same Core release**. The protocol namespace
`v0` alone does **not** guarantee compatibility between Core releases. Extensions
(HTTP gateways and SDKs) release independently and own their support declarations;
Core's release evidence is not an extension compatibility inventory. This MVP
introduces no upgrade guide, mixed-version operation, migration or rollback
safety guarantee. The disposable demo belongs to separate follow-up scope in
`ow1lab/noctiforge-demo`, not Core; it is not a publication gate or a production
reference deployment. Core does not publish gateways or SDKs.

The examples below describe the release interface, **not an announcement that
0.1.0 has been published**. A release must first pass the complete native and
pinned E2E gate. Failed, skipped, missing or unrelated evidence never authorizes
publication. In particular, implementing the pipeline or passing contract tests
is not a real SDK/HTTP E2E success.

## Download and verify the CLI

Only the CLI is distributed as a downloadable executable archive. GitHub Releases
at <https://github.com/ow1lab/NoctiForge/releases> contains:

- `noctiforge-cli-<version>-linux-x86_64.tar.gz` and
  `noctiforge-cli-<version>-linux-aarch64.tar.gz`;
- `SHA256SUMS`, covering those exact qualified archive bytes;
- `core-release-evidence.json`, with source/build inputs, archive checksums, OCI
  index and architecture-manifest identities, native coverage and E2E reference.

There are no Worker, scheduler or artifact-server executable download archives.
For example, after a successful release, on Linux x86-64:

```sh
VERSION=0.1.0
BASE="https://github.com/ow1lab/NoctiForge/releases/download/v$VERSION"
curl --fail --location --remote-name "$BASE/SHA256SUMS"
curl --fail --location --remote-name "$BASE/noctiforge-cli-$VERSION-linux-x86_64.tar.gz"
grep "  noctiforge-cli-$VERSION-linux-x86_64.tar.gz\$" SHA256SUMS | sha256sum --check -
tar -xzf "noctiforge-cli-$VERSION-linux-x86_64.tar.gz"
# Keep the entire extracted directory, including bundled libraries and licenses.
./noctiforge-cli-$VERSION-linux-x86_64/noctiforge --version
./noctiforge-cli-$VERSION-linux-x86_64/noctiforge --storage-path ./cli-state --help
```

On ARM64 choose `aarch64` instead of `x86_64`. Verify before extracting. Checksums
check integrity, not a separate publisher signature. See [CLI archives](cli-archives.md)
for the bundled loader/libraries, OS requirements, license/source obligations and
meaningful local import/invocation examples. No Nix installation/store or Rust
compiler is needed to run the extracted CLI. Use an isolated writable storage
path; the default system path may not be writable by your user.

## Service images

Each repository provides one multiarchitecture index, with Linux `amd64` and
`arm64` manifests. Container runtimes select the native architecture:

```text
ghcr.io/ow1lab/noctiforge-artifact:0.1.0
ghcr.io/ow1lab/noctiforge-scheduler:0.1.0
ghcr.io/ow1lab/noctiforge-worker:0.1.0
```

The artifact image runs the artifact-server application. For each service,
`:latest` resolves to the **same index digest** as the released version at the
end of successful publication. It is a moving alias, not a separate build.
Prefer an explicit version or `@sha256:<index-digest>` from the release evidence
when you do not want to follow future releases. A later release can move latest;
version identities are never silently replaced by the pipeline.

Images preserve the existing application flags. The default container user is
UID/GID 65532. Mount writable storage (for example at `/data`) and pass
`--storage-path /data` to each stateful service. Provide separate writable
volumes with suitable ownership for the artifact server and each Worker's
independent cache; never share them as a way to distribute artifacts. Run only
one artifact-server process per storage directory. A read-only root filesystem
is supported when required state is writable. Keep CLI publisher state separate.
No storage/protocol redesign is introduced by containerization.

Keep artifact, scheduler registration/invocation, and Worker gRPC endpoints on a
**private trusted network**; they have no public-network authentication or
authorization. Bind RPC listeners to the container network interface where
needed, and advertise a Worker endpoint reachable by the scheduler (not wildcard
or container-local loopback). Health/readiness listeners remain loopback-only:
probe inside the container rather than exposing health ports publicly. See
[image usage/runtime contracts](core-image-candidates.md),
[artifact image storage/network details](artifact-image-candidates.md), and the
[application guides](../README.md#applications) for flags and resource limits.
These are packaging contracts, not production deployment/HA support.

## Evidence and rebuilding

Release evidence names Core outputs and source SHA, SHA-256 identities for
`Cargo.toml`, `Cargo.lock`, `flake.lock`, and `rust-toolchain.toml`, and the tested
per-platform manifests in each multiarch index. Native package/app, standalone
CLI and image smoke checks run on **both** architectures. Full SDK/HTTP E2E runs
on **x86-64 only**. The evidence records the pinned E2E harness revision, NAR and
runner identities, candidate-bound outcome, original result reference, and
producing Actions run/attempt URL. Full cross-project diagnostics/extension
selections belong to E2E. The retained candidate artifact contains the full
results and logs; download it before its 30-day retention expires (repository
policy may shorten retention). Original absolute E2E paths are provenance, not
public download URLs.

To rebuild, check out the evidence's exact Core SHA and preserve its committed
locks/toolchain. On each corresponding native Linux host:

```sh
git clone https://github.com/ow1lab/NoctiForge.git
cd NoctiForge
git checkout <core_sha-from-evidence>
SYSTEM=x86_64-linux # aarch64-linux on ARM64
nix build --no-update-lock-file ".#packages.$SYSTEM.noctiforge-cli-archive" --out-link result-cli
for SERVICE in artifact scheduler worker; do
  nix build --no-update-lock-file ".#packages.$SYSTEM.noctiforge-$SERVICE-image" --out-link "result-$SERVICE"
done
```

The Nix pins, Cargo lock and toolchain select build inputs. Existing packages and
apps remain available at that revision. See [candidate preparation](release-candidates.md)
for native checks and E2E qualification. Rebuilding is distinct from promotion:
official promotion **never rebuilds**. These records are not an independently
verified bit-for-bit reproducibility certification or a promise of byte-identical
SDK debug guest builds.

## Maintainer publication and recovery

A canonical matching version-tag push runs preparation and qualification, then
publication only if preflight, **both native jobs**, and the complete qualification
job succeed. This is the tag-only `Release` workflow; there is no manual trigger.
PRs and pushes to `main` run only native `CI`, without index assembly,
cross-project SDK/HTTP qualification or publication.
Do not create a tag merely to test publication. The tag job downloads its own
qualification job's immutable Actions artifact ID and checks its SHA/run/attempt
bindings before any release write. A publication-only retry uses the original
qualification job's producing-attempt reference; native results from earlier
attempts of that same run are allowed only with matching source/build identities.
Only that job gets contents/packages write permissions. Restrict tag creation, workflow changes and registry/GitHub write
access to trusted maintainers; do not move a release's source tag. Retained JSON
is evidence, not a signature: the
command's caller must authenticate the producer and transport, not trust an
arbitrary downloaded `ready_for_promotion` flag.

The public promotion interface, for an authorized serialized maintainer with an
authenticated retained candidate and matching source checkout, is:

```text
python3 scripts/publish-release.py --candidate <retained-directory> \
  --tag <matching-vMAJOR.MINOR.PATCH> --source-sha <trusted-producing-source-sha> \
  --workflow-reference <trusted-producing-run/attempt-url> \
  --repository ow1lab/NoctiForge \
  --registry-prefix docker://ghcr.io/ow1lab/noctiforge --out <new-evidence-directory>
```

It requires Python 3.11+, Skopeo, `GH_TOKEN`, and registry authentication (e.g.
Skopeo login using `REGISTRY_AUTH_FILE`). The workflow realizes Skopeo from the
pinned Nix input; it does not rebuild Core. Skopeo `--all --preserve-digests`
transfers the exact qualified index/manifests/blobs without conversion. Its
`--insecure-policy` disables an unrelated image-signature policy lookup, **not
TLS or digest verification**; producer authentication plus the reverified
candidate is this MVP's trust boundary. No new signing/provenance service is
introduced. For isolated tests only, `--api-url http://127.0.0.1:<port>` and
`--registry-prefix oci:<temporary-path-prefix>` target local destinations.

Before mutation the command rechecks all native outcomes/source/locks, CLI
checksums, image archives and OCI blobs/platforms, exact native tested identities,
complete candidate-bound E2E and pinned harness evidence. It also resolves the
actual GitHub version ref (including annotated tags) to the qualified source
commit, and checks it again before aliases/public visibility. It checks every
existing version image and release asset. Existing identical outputs are accepted;
conflicting bytes/digests or unexpected assets fail without replacement. Only
expected CLI/checksum/evidence assets may be attached. It recovers authenticated
drafts through the Releases list, never relies solely on the published-tag lookup.
It uploads to a draft, verifies all assets and version indices, updates/reads back
latest aliases, then advertises the GitHub Release and verifies its visibility.

**There is no transaction across GitHub and three registry repositories.** A
partial failure may leave a draft, some assets/version tags, or some latest aliases
already advanced. It returns nonzero with the failing stage and actionable
`result.json`/`commands.log`; it does not advertise complete success or silently
roll back/delete identities. Forced runner loss can leave an unknown outcome.
Inspect every destination and retry the **identical retained candidate**, with
its original source/run bindings; do not rebuild or overwrite conflicts. A
published release with missing assets/images requires manual investigation.
Retrying an older candidate can move image latest back to that candidate: do not
use stale retries as an upgrade/rollback mechanism. GitHub latest is set when a
draft first becomes public, not reselected for an already public retry.

All official writers must share the workflow's global publication serialization
boundary. Registry writes do not support compare-and-swap; out-of-band writers
can race checks. No global atomicity/rollback safety is promised. Stop and
investigate conflicts rather than editing/deleting them automatically. Repository
and GHCR permissions (including existing package access) must allow the tag job;
permission/transport failures are failures, not an excuse to bypass qualification.

## Publication-contract tests (no official destinations)

```sh
nix build --no-update-lock-file --no-link .#checks.x86_64-linux.candidate-release-contract
# Or with Python (PyYAML installed) and Skopeo on PATH:
python3 -m unittest discover -s tests -v
```

These tests exercise the public subprocess boundary against an isolated local
GitHub REST contract server and **real Skopeo OCI layouts**. They verify exact
archive bytes/checksums, both architectures, index identities and identical
version/latest resolution, failure gating, conflicting identities, retry safety,
and partial upload/alias failures. The API server and native/E2E boundary doubles
are not actual GitHub/GHCR publication, native service execution or full E2E
success. Official registry credentials, tags and releases are not used in tests.
