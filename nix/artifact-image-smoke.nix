{ pkgs }:
let
  smoke = pkgs.replaceVars ./tests/artifact-image-smoke.py {
    PROTO = ../proto;
  };
in
pkgs.writeShellApplication {
  name = "artifact-image-smoke";
  runtimeInputs = [
    pkgs.python3
    pkgs.docker-client
    pkgs.skopeo
    pkgs.grpcurl
  ];
  text = ''
    exec python3 ${smoke} "$@"
  '';
}
