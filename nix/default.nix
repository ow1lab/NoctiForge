inputs @ {nixpkgs, ...}: let
  systems = [
    "x86_64-linux"
    "aarch64-linux"
  ];
  forAllSystems = nixpkgs.lib.genAttrs systems;
  perSystem = forAllSystems (
    system:
      import ./system.nix {
        inherit inputs system systems;
      }
  );
in {
  packages = forAllSystems (system: perSystem.${system}.packages);
  apps = forAllSystems (system: perSystem.${system}.apps);
  checks = forAllSystems (system: perSystem.${system}.checks);
  devShells = forAllSystems (system: {
    default = perSystem.${system}.devShell;
  });
  formatter = forAllSystems (system: perSystem.${system}.formatter);
}
