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
  mkServiceImage = import ./service-image.nix {inherit pkgs;};
  artifactImage = mkServiceImage {
    application = applications.noctiforge-artifact;
    service = "artifact";
  };
  workerImage = mkServiceImage {
    application = applications.noctiforge-worker;
    service = "worker";
  };
  schedulerImage = mkServiceImage {
    application = applications.noctiforge-scheduler;
    service = "scheduler";
  };
  artifactImageSmoke = import ./artifact-image-smoke.nix {inherit pkgs;};
  coreImageSmoke = import ./core-image-smoke.nix {inherit pkgs;};
  releasePreflight = import ./release-preflight.nix {
    inherit pkgs;
    inherit (commonArgs) version;
  };
  cliArchive = import ./cli-archive.nix {
    inherit pkgs system;
    cli = applications.noctiforge-cli;
    inherit (commonArgs) version;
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
      noctiforge-cli-archive = cliArchive;
      noctiforge-artifact-image = artifactImage;
      noctiforge-worker-image = workerImage;
      noctiforge-scheduler-image = schedulerImage;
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
      artifact-image-smoke = {
        type = "app";
        program = lib.getExe artifactImageSmoke;
        meta.description = "Qualify a native artifact-server OCI candidate with real publication and retrieval";
      };
      core-image-smoke = {
        type = "app";
        program = lib.getExe coreImageSmoke;
        meta.description = "Qualify native Core OCI candidates with real distributed invocation";
      };
      release-preflight = {
        type = "app";
        program = lib.getExe releasePreflight;
        meta.description = "Validate a Core release tag without publishing";
      };
      default = {
        type = "app";
        program = lib.getExe applications.noctiforge-cli;
        meta.description = "NoctiForge CLI";
      };
    };
  checks =
    applications
    // {
      candidate-release-contract = pkgs.runCommand "candidate-release-contract" {
        nativeBuildInputs = [(pkgs.python3.withPackages (ps: [ps.pyyaml])) pkgs.skopeo pkgs.bash pkgs.coreutils];
      } ''
        mkdir -p source/nix source/.github
        cp -r ${../.github/workflows} source/.github/workflows
        cp -r ${../scripts} source/scripts
        cp -r ${../tests} source/tests
        cp -r ${./tests} source/nix/tests
        cp ${../Cargo.toml} source/Cargo.toml
        cp ${../Cargo.lock} source/Cargo.lock
        cp ${../flake.lock} source/flake.lock
        cp ${../rust-toolchain.toml} source/rust-toolchain.toml
        chmod -R u+w source
        cd source
        python3 -m unittest discover -s tests -v
        python3 -m unittest discover -s nix/tests -v
        touch "$out"
      '';
      cli-archive = pkgs.runCommand "noctiforge-cli-archive-test" { nativeBuildInputs = [ pkgs.python3 ]; } ''
        bash ${./tests}/cli-archive.sh ${cliArchive} ${lib.escapeShellArg commonArgs.version} \
          ${if system == "x86_64-linux" then "x86_64" else "aarch64"}
        touch "$out"
      '';
      release-version = pkgs.runCommand "noctiforge-release-version-test" {} ''
        bash ${./tests/release-version.sh} \
          ${lib.escapeShellArg (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version} \
          ${applications.noctiforge-cli.version} cli ${lib.getExe applications.noctiforge-cli} \
          ${applications.noctiforge-worker.version} noctiforge-worker ${lib.getExe applications.noctiforge-worker} \
          ${applications.noctiforge-scheduler.version} noctiforge-scheduler ${lib.getExe applications.noctiforge-scheduler} \
          ${applications.noctiforge-artifact.version} artifact ${lib.getExe applications.noctiforge-artifact}
        touch "$out"
      '';
      release-preflight = pkgs.runCommand "noctiforge-release-preflight-test" {} ''
        bash ${./tests/release-preflight.sh} ${lib.escapeShellArg commonArgs.version} ${lib.getExe releasePreflight}
        touch "$out"
      '';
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
