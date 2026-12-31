#!/usr/bin/env bash
set -euo pipefail

# Public candidate-directory contract; this check does not rebuild the executable.
candidate=$(realpath "$1")
version=$2
arch=$3
archive="noctiforge-cli-${version}-linux-${arch}.tar.gz"
(cd "$candidate" && sha256sum --strict --check SHA256SUMS)
python3 - "$candidate" "$version" "$arch" "$archive" <<'PY'
import hashlib
import json
from pathlib import Path
import sys
candidate, version, arch, archive = sys.argv[1:]
root = Path(candidate)
metadata = json.loads((root / 'metadata.json').read_text())
assert metadata == {
    'schema_version': 1, 'component': 'cli', 'version': version,
    'os': 'linux', 'architecture': arch, 'archive': archive,
    'sha256': hashlib.sha256((root / archive).read_bytes()).hexdigest(),
}, metadata
PY
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -xzf "$candidate/$archive" -C "$work"
cli="$work/noctiforge-cli-${version}-linux-${arch}/noctiforge"
test "$("$cli" --version)" = "cli $version"
"$cli" --help | grep -q -- '--storage-path'
# The fixture implements the SDK ABI and returns the exact bytes "ok".
fixture=$(dirname "$(realpath "$0")")/fixtures/ok.wasm
digest=$("$cli" --storage-path "$work/state" import "$fixture")
[[ "$digest" =~ ^[0-9a-f]{64}$ ]]
"$cli" --storage-path "$work/state" invoke "$digest" '{}' > "$work/response"
printf ok | cmp - "$work/response"
# A distinct repository cannot resolve the imported manifest.
if "$cli" --storage-path "$work/empty" invoke "$digest" '{}' >"$work/unexpected" 2>"$work/error"; then
  echo 'isolated empty repository unexpectedly resolved the artifact' >&2
  exit 1
fi
test ! -s "$work/unexpected"
echo "CLI archive behavior passed: $version linux-$arch"
