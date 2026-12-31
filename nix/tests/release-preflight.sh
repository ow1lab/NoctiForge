#!/usr/bin/env bash
set -euo pipefail

version=$1
shift

# Exercise the public command without any publication credentials.
unset GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN
unset REGISTRY_AUTH_FILE DOCKER_CONFIG

"$@" "v$version" > accepted.txt
grep -F "v$version" accepted.txt
grep -F "$version" accepted.txt

if "$@" v999.998.997 > rejected.txt 2>&1; then
  echo "Mismatched release tag unexpectedly accepted" >&2
  exit 1
fi
grep -F "v$version" rejected.txt
grep -F "v999.998.997" rejected.txt

for tag in '' 0.1.0 v0.1 v01.1.0 v0.01.0 v0.1.00 v0.1.0-rc.1 v0.1.0+build refs/tags/v0.1.0 'v0.1.0 ' 'v0.1.0;echo unexpected'; do
  if "$@" "$tag" > invalid.txt 2>&1; then
    printf 'Invalid release tag unexpectedly accepted: <%s>\n' "$tag" >&2
    exit 1
  fi
  grep -F 'Invalid release tag' invalid.txt
  grep -F 'vMAJOR.MINOR.PATCH' invalid.txt
  grep -F "v$version" invalid.txt
done

if "$@" > usage.txt 2>&1; then
  echo 'Missing release tag unexpectedly accepted' >&2
  exit 1
fi
grep -F 'Usage: release-preflight <vMAJOR.MINOR.PATCH>' usage.txt

if "$@" "v$version" extra > usage.txt 2>&1; then
  echo 'Extra arguments unexpectedly accepted' >&2
  exit 1
fi
grep -F 'Usage: release-preflight <vMAJOR.MINOR.PATCH>' usage.txt
