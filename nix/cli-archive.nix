{
  pkgs,
  cli,
  version,
  system,
}:
let
  arch =
    {
      x86_64-linux = "x86_64";
      aarch64-linux = "aarch64";
    }
    .${system};
  loader =
    {
      x86_64-linux = "ld-linux-x86-64.so.2";
      aarch64-linux = "ld-linux-aarch64.so.1";
    }
    .${system};
  name = "noctiforge-cli-${version}-linux-${arch}";
in
pkgs.runCommand "${name}-archive"
  {
    nativeBuildInputs = [
      pkgs.patchelf
      pkgs.jq
    ];
    # Transport files have no Nix requisites; clean native smoke checks prove
    # runtime portability separately (compressed ELF content is not scanned).
    allowedReferences = [ ];
  }
  ''
      mkdir -p "$out" "${name}/lib" "${name}/libexec"
      cp ${cli}/bin/noctiforge "${name}/libexec/noctiforge"
      chmod u+w "${name}/libexec/noctiforge"
      # Collect the ELF dependency graph, not the whole Nix closure. Every needed
      # library is resolved from the original object's pinned RPATH before patching.
      copy_dependencies() {
        local object=$1 needed directory resolved
        for needed in $(patchelf --print-needed "$object"); do
          test ! -e "${name}/lib/$needed" || continue
          resolved=
          IFS=: read -ra directories <<< "$(patchelf --print-rpath "$object")"
          for directory in "''${directories[@]}"; do
            if test -f "$directory/$needed"; then
              resolved="$directory/$needed"
              break
            fi
          done
          # glibc's own libraries may have no RPATH.
          if test -z "$resolved" && test -f "${pkgs.glibc}/lib/$needed"; then
            resolved="${pkgs.glibc}/lib/$needed"
          fi
          test -n "$resolved" || { echo "Unresolved dependency: $needed" >&2; exit 1; }
          cp -L "$resolved" "${name}/lib/$needed"
          chmod u+w "${name}/lib/$needed"
          copy_dependencies "$resolved"
        done
      }
      copy_dependencies ${cli}/bin/noctiforge
      cp -L ${pkgs.glibc}/lib/${loader} "${name}/lib/${loader}"
      chmod u+w "${name}/lib/${loader}"
      for object in "${name}"/lib/* "${name}/libexec/noctiforge"; do
        # The loader is position-independent bootstrap code, not an ordinary DSO;
        # rewriting its program headers can prevent it from bootstrapping itself.
        test "$(basename "$object")" = '${loader}' && continue
        patchelf --set-rpath '$ORIGIN' "$object"
      done
      # The launcher explicitly uses the bundled loader. Direct execution of the
      # private ELF must never silently use the build host's Nix interpreter.
      patchelf --set-interpreter /noctiforge-use-the-launcher "${name}/libexec/noctiforge"
      cat > "${name}/noctiforge" <<'LAUNCHER'
    #!/bin/sh
    set -eu
    base=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
    exec "$base/lib/${loader}" --inhibit-cache --library-path "$base/lib" "$base/libexec/noctiforge" "$@"
    LAUNCHER
      chmod +x "${name}/noctiforge"
      cp ${../LICENSE} "${name}/LICENSE"
      mkdir "${name}/licenses"
      tar -xOf ${pkgs.glibc.src} --wildcards --no-wildcards-match-slash '*/COPYING.LIB' > "${name}/licenses/glibc-LGPL-2.1.txt"
      tar -xOf ${pkgs.stdenv.cc.cc.src} --wildcards --no-wildcards-match-slash '*/COPYING.RUNTIME' > "${name}/licenses/gcc-runtime-exception.txt"
      tar -xOf ${pkgs.stdenv.cc.cc.src} --wildcards --no-wildcards-match-slash '*/COPYING3' > "${name}/licenses/gcc-GPL-3.txt"
      cat > "${name}/licenses/SOURCES.txt" <<'SOURCES'
    GNU C Library ${pkgs.glibc.version} (LGPL-2.1-or-later):
    ${builtins.head pkgs.glibc.src.urls}
    GCC runtime ${pkgs.stdenv.cc.cc.version} (GPL-3.0-or-later WITH GCC-exception-3.1):
    ${builtins.head pkgs.stdenv.cc.cc.src.urls}
    Exact source hashes, build recipes and patches are recorded in the nixpkgs
    revision pinned by this Core source revision's flake.lock.
    SOURCES
      tar --sort=name --mtime=@1 --owner=0 --group=0 --numeric-owner -cf - "${name}" | gzip -n > "$out/${name}.tar.gz"
      (cd "$out" && sha256sum "${name}.tar.gz" > SHA256SUMS)
      jq -n --arg version '${version}' --arg architecture '${arch}' \
        --arg archive '${name}.tar.gz' --arg sha256 "$(cut -d' ' -f1 "$out/SHA256SUMS")" \
        '{schema_version: 1, component: "cli", version: $version, os: "linux", architecture: $architecture, archive: $archive, sha256: $sha256}' \
        > "$out/metadata.json"
  ''
