#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 3 ]]; then
  echo "Usage: $0 CANDIDATE_DIRECTORY CORE_VERSION ARCHITECTURE" >&2
  exit 2
fi
candidate=$(realpath "$1")
version=$2
arch=$3
case "$arch" in x86_64|aarch64) ;; *) echo "Unsupported architecture: $arch" >&2; exit 2 ;; esac
test "$(uname -m)" = "$arch" || { echo 'Native runner architecture mismatch' >&2; exit 1; }
tests=$(cd -- "$(dirname -- "$0")/../nix/tests" && pwd)
# Multi-architecture index pinned for a repeatable, non-Nix userspace. There is
# no build/toolchain installation and no network or host store in the test.
image=python:3.13-slim-bookworm@sha256:e7eb637a371cde6969075753238611dfda78dc9eeea4b5790708ebf4f1addee7
docker run --rm --pull=missing --network=none --read-only \
  --cap-drop=ALL --security-opt=no-new-privileges \
  --user "$(id -u):$(id -g)" --tmpfs /tmp:rw,exec,mode=1777 \
  --mount "type=bind,source=$candidate,target=/candidate,readonly" \
  --mount "type=bind,source=$tests,target=/tests,readonly" \
  "$image" bash -euc '
    test "$(uname -m)" = "$2"
    test ! -e /nix
    ! command -v nix
    ! command -v cargo
    ! command -v rustc
    unset NOCTIFORGE_ARTIFACT_ENDPOINT
    export HOME=/tmp RUST_LOG=off
    timeout 120 bash /tests/cli-archive.sh /candidate "$1" "$2"
  ' smoke "$version" "$arch"
