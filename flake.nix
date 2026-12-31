{
  description = "SUPERSTRIKE Control: click feel, DPI and polling rate for the Logitech G PRO X2/X3 SUPERSTRIKE on Linux";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      nixos = pkgs: module: settings: (nixpkgs.lib.nixosSystem {
        system = pkgs.stdenv.hostPlatform.system;
        modules = [
          module
          {
            programs.superstrike = settings // { enable = true; };
            boot.loader.grub.enable = false;
            fileSystems."/" = { device = "none"; fsType = "tmpfs"; };
            system.stateVersion = "25.11";
          }
        ];
      }).config.system.build.etc;
    in
    {
      packages = forAll (pkgs: rec {
        superstrike-control = pkgs.callPackage ./nix/package.nix { };
        default = superstrike-control;
      });

      apps = forAll (pkgs:
        let bin = name: {
          type = "app";
          program = "${self.packages.${pkgs.stdenv.hostPlatform.system}.default}/bin/${name}";
        }; in
        { default = bin "superstrike-gui"; cli = bin "superstrike-hits"; });

      nixosModules.default = import ./nix/module.nix self;
      overlays.default = final: prev: { superstrike-control = final.callPackage ./nix/package.nix { }; };

      # building the package runs the test-suite; the other two build a NixOS system with the module
      checks = forAll (pkgs: {
        package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        module = nixos pkgs self.nixosModules.default { watcher.autoStart = true; trayAtLogin = true; };
        module-without-flakes = nixos pkgs ./nix/nixos.nix { };
      });
    };
}
