# Standalone Linux CLI candidates

The CLI is the only Core executable packaged as a downloadable archive. There
are no service binary downloads or CLI container images. These outputs and the
native `CI` checks prepare **test candidates**, not official GitHub Releases.
Only the tag-only [Release workflow](release-candidates.md) can qualify and
publish the exact outputs; the local commands here never publish.

## Build from committed inputs

Check out the desired committed Core revision, including `flake.lock`,
`Cargo.lock`, and `rust-toolchain.toml`. On each matching native Linux machine:

```sh
# x86-64
nix build --no-update-lock-file .#packages.x86_64-linux.noctiforge-cli-archive --out-link result-cli
# ARM64 (run on an ARM64 builder)
nix build --no-update-lock-file .#packages.aarch64-linux.noctiforge-cli-archive --out-link result-cli
```

The native `nix build .#noctiforge-cli-archive` shorthand selects the host system.
The build uses the existing pinned Nix/Crane/Rust CLI build, not a second Cargo
build pipeline. The authoritative version is `workspace.package.version` in the
root `Cargo.toml`. Existing `.#noctiforge-cli`, the default package, `.#all`, and
`nix run .#noctiforge-cli -- ...` remain unchanged.

Each output directory contains exactly the candidate transport files:

- `noctiforge-cli-<version>-linux-x86_64.tar.gz` or
  `noctiforge-cli-<version>-linux-aarch64.tar.gz`;
- `SHA256SUMS`, with the SHA-256 checksum and relative archive filename;
- `metadata.json`, with `schema_version` (currently `1`), `component` (`cli`),
  `version`, `os` (`linux`), `architecture` (`x86_64` or `aarch64`), `archive`
  (relative filename), and `sha256` (lowercase hexadecimal checksum).

Keep architecture directories separate when transporting their `SHA256SUMS`
and `metadata.json`. Copy all three files unchanged to later qualification and
publication steps. Do not rebuild after qualifying them. Bind these file
identities to the source revision and check run in the consuming release
pipeline. CI retains files under `candidates/cli/` in `ci-<nix-system>` together
with native smoke logs. Release retains native artifacts as `<nix-system>`;
failed runs retain diagnostics but are **not** qualified candidates.

## Verify and use without Nix

For example, given the x86-64 `0.1.0` candidate files in the current directory:

```sh
sha256sum --check SHA256SUMS
tar -xzf noctiforge-cli-0.1.0-linux-x86_64.tar.gz
./noctiforge-cli-0.1.0-linux-x86_64/noctiforge --help
./noctiforge-cli-0.1.0-linux-x86_64/noctiforge --version
./noctiforge-cli-0.1.0-linux-x86_64/noctiforge --storage-path "$PWD/state" import function.wasm
```

Use the matching architecture and actual Core version. A checksum verifies file
integrity, not publisher authenticity. Keep the **entire extracted directory**
together, not just its `noctiforge` launcher. It includes a private ELF executable,
its ELF dependencies (including glibc and the loader), the project license, and
runtime library license texts/source locations in `licenses/`.
The launcher uses the bundled loader and relative library directory; runtime
ELF search paths are relocated rather than relying on `/nix/store`. The private
ELF is not a standalone entry point. The target needs a normal Linux kernel,
POSIX `/bin/sh` and `dirname`; it does not need Nix, a Nix store, Rust, or Cargo.
For HTTPS remotes, provide the target system's normal CA certificates. This is
not a statically linked binary and does not promise every Linux distribution or
kernel version. Runtime library build recipes, source hashes and patches follow
the pinned nixpkgs inputs. Redistribution must also respect those libraries'
licenses and source-availability obligations, not just Core's Apache license.

Use an isolated writable `--storage-path`; the default `/var/lib/noctiforge/cli`
may not be writable by your user. See the [CLI guide](../apps/cli/README.md) for
import, local invocation, publication and cleanup behavior.

## Native clean-environment qualification

On a native x86-64 or ARM64 Linux host with Docker access:

```sh
# Copy immutable candidates; the clean container is never given the Nix store.
mkdir candidate
cp -L result-cli/* candidate/
bash scripts/smoke-cli-archive.sh candidate 0.1.0 x86_64
# On ARM64, use the ARM64 candidate and replace x86_64 with aarch64.
```

The command consumes existing files and never rebuilds them. It runs in a pinned
multi-architecture Debian/Python image with no Nix installation, no `/nix`, no
Rust toolchain, no network, a read-only root and candidate mounts, and isolated
writable temporary state. Python only checks candidate metadata. Checks verify
actual archive checksums and metadata, help/version agreement, a real WASM
import returning a manifest digest, local invocation returning exactly `ok`, and
failure to resolve that digest from a different empty repository. The fixture's
SDK ABI is documented in `nix/tests/fixtures/ok.wat`; its compiled `.wasm` is
committed so the clean environment needs no guest compiler.

The shared native matrix in CI and Release executes these checks on `ubuntu-24.04` and
`ubuntu-24.04-arm`, rejecting runner architecture mismatches. Missing Docker
access, acquisition failures, and command failures are hard failures, not skips.
Archive building or cross-building is **not** native execution evidence.
The supporting `checks.<system>.cli-archive` check exercises the same public
archive/CLI contract inside Nix, but does **not** replace the clean-container
check. Run it locally with:

```sh
nix build --no-update-lock-file --no-link .#checks.x86_64-linux.cli-archive
nix flake check --all-systems --no-build
```

Fresh successful clean native results for **both** architectures are required
before treating candidates as qualified. Docker access failures and unavailable
native ARM64 execution must be reported as environmental gaps, not successful
checks. No full E2E qualification is claimed by these CLI-only checks.

To regenerate the committed guest fixture from its WAT source with the pinned
Nix input (this is not needed to consume an archive):

```sh
nix shell --inputs-from . nixpkgs#wabt --command \
  wat2wasm nix/tests/fixtures/ok.wat -o nix/tests/fixtures/ok.wasm
```
