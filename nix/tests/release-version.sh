#!/usr/bin/env bash
set -euo pipefail

expected_version=$1
shift

# Each application supplies its public package version, reported name and executable.
while [[ "$#" -gt 0 ]]; do
  package_version=$1
  name=$2
  executable=$3
  shift 3

  if [[ "$package_version" != "$expected_version" ]]; then
    printf '%s package version: expected %s, got %s\n' "$name" "$expected_version" "$package_version" >&2
    exit 1
  fi
  actual=$("$executable" --version)
  if [[ "$actual" != "$name $expected_version" ]]; then
    printf '%s --version: expected <%s %s>, got <%s>\n' "$executable" "$name" "$expected_version" "$actual" >&2
    exit 1
  fi
done
