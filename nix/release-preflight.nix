{ pkgs, version }:
pkgs.writeShellApplication {
  name = "release-preflight";
  text = ''
    version=${pkgs.lib.escapeShellArg version}
    if [[ "$#" -ne 1 ]]; then
      printf 'Usage: release-preflight <vMAJOR.MINOR.PATCH> (expected v%s)\n' "$version" >&2
      exit 1
    fi
    if [[ ! "$1" =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
      printf 'Invalid release tag <%s>; use vMAJOR.MINOR.PATCH without leading zeros, prerelease or build suffixes (expected v%s).\n' "$1" "$version" >&2
      exit 1
    fi
    if [[ "$1" != "v$version" ]]; then
      printf 'Release tag %s does not match Core version %s; expected v%s.\n' "$1" "$version" "$version" >&2
      exit 1
    fi
    printf 'Release tag %s matches Core version %s\n' "$1" "$version"
  '';
}
