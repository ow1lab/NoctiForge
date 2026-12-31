{
  pkgs,
  crane,
  systems,
}:
let
  inherit (pkgs) lib;
  toolchain = pkgs.rust-bin.fromRustupToolchainFile ../rust-toolchain.toml;
  craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;
  src = lib.cleanSourceWith {
    src = ../.;
    filter = path: type: (craneLib.filterCargoSources path type) || (lib.hasSuffix ".proto" path);
  };
  commonArgs = {
    inherit src;
    pname = "noctiforge";
    version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;
    strictDeps = true;
    cargoExtraArgs = "--workspace";
    nativeBuildInputs = [
      pkgs.pkg-config
      pkgs.protobuf
    ];
    PROTOC = "${pkgs.protobuf}/bin/protoc";
  };
  cargoArtifacts = craneLib.buildDepsOnly (
    commonArgs
    // {
      env.CARGO_BUILD_WARNINGS = "allow";
    }
  );
in
{
  inherit
    craneLib
    src
    commonArgs
    cargoArtifacts
    ;
  mkApplication =
    {
      pname,
      cargoPackage,
      cargoBin,
      command ? cargoBin,
    }:
    craneLib.buildPackage (
      commonArgs
      // {
        inherit pname cargoArtifacts;
        cargoExtraArgs = "-p ${cargoPackage} --bin ${cargoBin}";
        # Tests run once for the entire workspace in checks.tests.
        doCheck = false;
        postInstall = lib.optionalString (command != cargoBin) ''
          mv "$out/bin/${cargoBin}" "$out/bin/${command}"
        '';
        meta = {
          description = "NoctiForge ${pname}";
          license = lib.licenses.asl20;
          platforms = systems;
          mainProgram = command;
        };
      }
    );
}
