{
  inputs,
  system,
  systems,
}: let
  inherit (inputs) nixpkgs crane rust-overlay;
  pkgs = import nixpkgs {
    inherit system;
    overlays = [rust-overlay.overlays.default];
  };
  inherit (pkgs) lib;
  common = import ./common.nix {inherit pkgs crane systems;};
  inherit
    (common)
    craneLib
    src
    commonArgs
    cargoArtifacts
    ;
  applicationArgs = {inherit (common) mkApplication;};
  applications = {
    noctiforge-cli = import ./apps/cli.nix applicationArgs;
    noctiforge-worker = import ./apps/worker.nix applicationArgs;
    noctiforge-scheduler = import ./apps/scheduler.nix applicationArgs;
    noctiforge-artifact = import ./apps/artifact.nix applicationArgs;
  };
  all = pkgs.symlinkJoin {
    name = "noctiforge-all-${commonArgs.version}";
    paths = builtins.attrValues applications;
  };
in {
  packages =
    applications
    // {
      inherit all;
      default = applications.noctiforge-cli;
    };
  apps =
    lib.mapAttrs (_: package: {
      type = "app";
      program = lib.getExe package;
      meta.description = package.meta.description;
    })
    applications
    // {
      default = {
        type = "app";
        program = lib.getExe applications.noctiforge-cli;
        meta.description = "NoctiForge CLI";
      };
    };
  checks =
    applications
    // {
      tests = craneLib.cargoNextest (
        commonArgs
        // {
          inherit cargoArtifacts;
          cargoNextestExtraArgs = "--all-targets";
          # HTTPS endpoint construction loads native roots even without connecting.
          SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
        }
      );
      fmt = craneLib.cargoFmt {
        inherit src;
        inherit (commonArgs) pname version;
      };
      smoke = pkgs.runCommand "noctiforge-smoke" {} ''
        ${lib.getExe applications.noctiforge-cli} --help > /dev/null
        ${lib.getExe applications.noctiforge-cli} --version > /dev/null
        ${lib.getExe applications.noctiforge-worker} --help > /dev/null
        ${lib.getExe applications.noctiforge-scheduler} --help > /dev/null
        ${lib.getExe applications.noctiforge-artifact} --help > /dev/null
        touch "$out"
      '';
    };
  devShell = craneLib.devShell {
    inputsFrom = [cargoArtifacts];
    packages = with pkgs; [
      cargo-nextest
      protobuf
      grpcurl
      jq
    ];
    PROTOC = "${pkgs.protobuf}/bin/protoc";
  };
  formatter = pkgs.nixfmt;
}
