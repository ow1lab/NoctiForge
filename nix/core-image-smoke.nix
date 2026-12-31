{ pkgs }:
let
  smoke = pkgs.replaceVars ./tests/core-image-smoke.py {
    PROTO = ../proto;
    FIXTURE = ./tests/fixtures/ok.wasm;
  };
in
pkgs.writeShellApplication {
  name = "core-image-smoke";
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
