# Preparing a Core release candidate

The preparation and qualification jobs in `Release`
(`.github/workflows/release.yml`) have **contents: read** only: these jobs and the
public candidate command perform no GitHub Release, registry upload, official
version tag, or `latest` update. Candidate transport uses this run's Actions artifacts and local OCI
layouts, not an official registry. A separate write-permission job may promote
only a successful **tag-push** candidate; see [Core releases](core-releases.md).
Only version-tag pushes run this workflow; PRs run native CI instead. Use
components from the same Core release; `v0` is not a cross-release compatibility
guarantee. Extensions release independently.

## Public candidate-release command

Run from a clean committed Core checkout, with Python 3.11+, Nix, Git and, for
native qualification, a local native Linux Docker daemon. All Nix commands use
`--no-update-lock-file`. The authoritative version is the workspace version in
`Cargo.toml`; preflight also invokes the existing pinned Nix `release-preflight`
app. Source SHA and SHA-256 identities for `Cargo.toml`, `Cargo.lock`,
`flake.lock`, and `rust-toolchain.toml` bind every architecture to the same
source/build inputs. Tracked modifications are rejected. Untracked files are
not release inputs; builds must use the committed flake source.

```sh
python3 scripts/candidate-release.py preflight --tag v0.1.0 --out preflight
# Run each command on its corresponding native host, with a NEW output directory:
python3 scripts/candidate-release.py native --tag v0.1.0 \
  --system x86_64-linux --out incoming/x86_64-linux
python3 scripts/candidate-release.py native --tag v0.1.0 \
  --system aarch64-linux --out incoming/aarch64-linux
# Transport both directories unchanged to a native x86-64 Docker-capable host:
python3 scripts/candidate-release.py qualify --tag v0.1.0 \
  --native-root incoming --out candidate
```

A matching `vMAJOR.MINOR.PATCH` push runs this path automatically. Mismatch,
prerelease/build suffixes, and malformed tags fail before candidate preparation.
Only an actual matching tag push may reach publication after the complete gate
passes. The workflow consumes its own run's outputs, not the older #46–48
artifacts or example checksums.

## Ordinary CI: native tests, not release qualification

`CI` (`.github/workflows/ci.yml`) runs on every pull request and pushes to `main`.
Feature-branch pushes are tested through their PR, not with a duplicate push run;
branches without a PR do not start CI. Superseded CI runs for the same ref are
cancelled. Release runs are never cancelled by a newer run.

CI has one native matrix (x86-64 and ARM64), each calling the shared implementation:

```sh
python3 scripts/candidate-release.py native --test-candidate \
  --system x86_64-linux --out evidence
```

`--test-candidate` derives the expected version string without creating a Git tag.
This runs all flake workspace/contract/application tests, the bundle, and each
portable CLI, artifact-image and full Core native smoke once per architecture.
Internal candidate builds support those tests; CI does not assemble multiarch
indices, invoke cross-project SDK/HTTP E2E, or publish packages/releases. Native
CI success is not release qualification. CI artifacts `ci-<nix-system>` retain
native outcomes, logs and test candidates for seven days, not promotion inputs.
PR checkout may be a synthetic merge SHA; that exact SHA is recorded.

## Native and cross-project release qualification

Native mode runs all existing flake checks (including workspace/package/app,
version and archive checks), the application bundle, the clean non-Nix portable
CLI check, the artifact publication/retrieval image check, and the distributed
Core image invocation smoke. It copies each Nix-produced CLI archive and OCI
archive once and passes those copies unchanged to the checks. Both architectures
must pass. See [CLI archives](cli-archives.md),
[artifact image checks](artifact-image-candidates.md), and
[Core image checks](core-image-candidates.md) for runtime coverage.

Qualification verifies both native results, all required check outcomes, source
and lock identities, checksum/manifest/config/layer bytes, OCI platform metadata,
and the candidates recorded by the native smoke results. For each service it
assembles a local multiarch OCI layout with **exactly** the two natively tested
manifests, preserving their bytes and blobs. No Docker re-export, image conversion,
registry upload, emulation, or replacement build is used. Skopeo can consume each
layout as `oci:candidate/multiarch/<service>:candidate`.

Only then does it invoke the E2E-owned public app:

```text
nix run --no-update-lock-file github:ow1lab/noctiforge-e2e/ca8749ffed386b1ebd9fb1bcb5624a750403c503 -- \
  --core-candidate <candidate/e2e-candidate.json> --results-dir <candidate/e2e>
```

The pin is the exact implementation in [E2E PR #8](https://github.com/ow1lab/noctiforge-e2e/pull/8),
not yet a claim that the PR is merged. Its
[public contract](https://github.com/ow1lab/noctiforge-e2e/blob/ca8749ffed386b1ebd9fb1bcb5624a750403c503/docs/core-candidate-qualification.md)
remains authoritative. The descriptor uses this candidate's actual x86-64 CLI
checksum and OCI archive checksums/manifest digests. Core passes no gateway/SDK
selection and implements no extension or service orchestration. E2E owns that
selection, SDK/gateway builds and exact HTTP-to-guest assertion. A zero process
exit **and** passed, candidate-bound result are required: exact descriptor,
verified output metadata, x86-64 SDK/HTTP coverage, pinned harness revision/NAR
identity, runner content identity, and retained result reference. An unrelated
source-only pass cannot qualify these outputs. ARM64 coverage is native smoke,
**not** full ARM64 SDK/HTTP E2E.

## Failure, retention and bounds

The command returns nonzero and retains `result.json`, stage, error and logs on
ordinary exceptions and SIGINT/SIGTERM. Commands have explicit bounds (native
build/check commands 3600 seconds each, CLI smoke 300, artifact smoke 900, Core
smoke 1200, E2E 7500); underlying smoke/E2E commands have their own bounded waits
and owned-resource cleanup. Job timeouts, forced termination, runner/host loss,
checkout or Nix-install action failure cannot guarantee command evidence or
cleanup. Those are visible as failed setup/job steps, and absent native evidence
still blocks qualification. Upload steps run with `always()` where the runner
permits it, including failed preparation/qualification runs.

`failure_class` is `application` or `environment/dependency`; neither is success.
Native-host mismatch, missing external tools, native smoke's environment stage,
and recognized dependency/transport diagnostics are environment failures. Build,
packaging, test, invocation, identity and unknown failures default to application.
The original stdout/stderr and nested native/E2E results remain authoritative;
message recognition is not a promise to classify every future Nix/network error.
Missing, failed, or skipped required stages never set `ready_for_promotion`.

Artifacts are retained for **30 days** (subject to repository policy). Each
native artifact is named `<nix-system>`; the combined artifact is
`core-release-candidate-<run-id>-<attempt>`. Preserve/download it before expiry.
Core `result.json` includes the Actions run/attempt URL when available and a
portable `e2e.retained_result` path. E2E's original absolute `result_reference`
is preserved as provenance, not mistaken for a durable download URL. Full E2E
diagnostics stay in `e2e/`; Core's summary is only its own inputs/identities,
coverage, and harness/result identity/outcome, not a compatibility inventory.

## Promotion input: promote without rebuilding

The complete retained directory is the promotion input, not a new build recipe:

- `result.json`: schema 1; require `status: passed` and
  `ready_for_promotion: true`, matching tag/version/source/build inputs, both
  native systems and `x86_64-linux-sdk-http` E2E coverage.
- `native/<system>/candidates/cli/`: original `.tar.gz`, `metadata.json`,
  `SHA256SUMS`; `result.cli[system]` gives relative archive path and SHA-256.
- `native/<system>/candidates/{artifact,scheduler,worker}/`: original
  `image.tar`, `manifest.json`, `candidate.json` and corresponding native results.
- `multiarch/<service>/`: complete OCI layout. `candidate-index.json` is the
  exact multiarch index blob; `result.images[service]` gives its digest,
  relative layout/index paths and exact platform descriptors. `index.json` is
  the OCI-layout entrypoint pointing to that blob under the local `candidate`
  reference; it is **not** itself the release index digest.
- `e2e-candidate.json`, `e2e/result.json`, logs and native results bind the
  qualification to the transported bytes. Descriptor paths are original-host
  paths; use retained relative candidate paths for promotion, not a rerun of an
  obsolete descriptor on a different host.

The [publication command and tag-only workflow job](core-releases.md#maintainer-publication-and-recovery)
authenticate the producing run/artifact, reverify these bytes and evidence,
preserve OCI manifests/index digest (including during registry transport), and
reject existing versions with different outputs. They use the qualified CLI
bytes and index, never a rebuild or replacement index. The candidate command
itself neither implements nor authorizes publication side effects. GitHub Release
retry rules and non-atomic partial-failure recovery are documented separately.

## Repeatable behavioral tests and current limits

```sh
nix build --no-update-lock-file --no-link .#checks.x86_64-linux.candidate-release-contract
# Or with Python (PyYAML installed) and Skopeo on PATH:
python3 -m unittest discover -s tests -v
```

Tests exercise the highest public subprocess seam, real on-disk candidate
transport/integrity and real local Skopeo index selection. External Nix, Git,
Docker, native smoke and E2E boundary doubles follow their documented output
contracts; they are **not builds, real smoke, SDK compilation or HTTP guest
qualification**. They cover successful preparation, mismatched versions, missing
architecture/checks, dirty source, changed archive bytes, failed checks/CLI/image
smoke, dependency/environment failures, failed E2E, unrelated/unverified E2E
outputs and wrong harness identity. Existing real native #46–48 CI evidence is
historical supporting coverage, not a new complete release-candidate E2E pass.
A fresh version-tag Release run must actually pass the pinned SDK/HTTP candidate
invocation before any candidate is ready; ordinary CI and this implementation
alone do not assert that success.
