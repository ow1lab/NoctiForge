# Build an immutable, local-only OCI candidate. The Nix closure lives in the
# image; only the explicitly mounted service state is writable at runtime.
{ pkgs }:
{
  application,
  service,
}:
let
  inherit (pkgs) lib;
  architecture =
    {
      x86_64-linux = "amd64";
      aarch64-linux = "arm64";
    }
    .${pkgs.stdenv.hostPlatform.system};
  name = "localhost/noctiforge-${service}-candidate";
  tag = "${application.version}-${architecture}";
  dockerArchive = pkgs.dockerTools.buildLayeredImage {
    inherit name tag;
    contents = [
      application
      pkgs.curl
    ];
    config = {
      Entrypoint = [ (lib.getExe application) ];
      User = "65532:65532";
      WorkingDir = "/";
      Labels = {
        "org.opencontainers.image.title" = "NoctiForge ${service}";
        "org.opencontainers.image.version" = application.version;
        "org.opencontainers.image.source" = "https://github.com/ow1lab/NoctiForge";
      };
    };
  };
in
pkgs.runCommand "noctiforge-${service}-image-${application.version}-${architecture}"
  {
    nativeBuildInputs = [
      pkgs.skopeo
      pkgs.jq
    ];
    passthru = {
      inherit architecture;
      version = application.version;
    };
  }
  ''
    mkdir -p "$out"
    skopeo --tmpdir "$TMPDIR" --insecure-policy copy \
      docker-archive:${dockerArchive} \
      "oci-archive:$out/image.tar:${name}:${tag}"
    skopeo --tmpdir "$TMPDIR" inspect --raw "oci-archive:$out/image.tar" > "$out/manifest.json"
    manifest_digest="sha256:$(sha256sum "$out/manifest.json" | cut -d' ' -f1)"
    config_digest=$(jq -er '.config.digest' "$out/manifest.json")
    archive_sha256=$(sha256sum "$out/image.tar" | cut -d' ' -f1)
    jq -n \
      --arg service ${lib.escapeShellArg service} \
      --arg version ${lib.escapeShellArg application.version} \
      --arg system ${lib.escapeShellArg pkgs.stdenv.hostPlatform.system} \
      --arg architecture ${lib.escapeShellArg architecture} \
      --arg reference ${lib.escapeShellArg "${name}:${tag}"} \
      --arg manifestDigest "$manifest_digest" \
      --arg configDigest "$config_digest" \
      --arg archiveSha256 "$archive_sha256" \
      '{service: $service, version: $version, system: $system, os: "linux",
        architecture: $architecture, reference: $reference,
        manifestDigest: $manifestDigest, configDigest: $configDigest,
        archiveSha256: $archiveSha256}' > "$out/candidate.json"
  ''
