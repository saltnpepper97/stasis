{
  description = "An idle manager for Wayland";

  inputs.nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      manifest = (lib.importTOML ./Cargo.toml).package;
      version = "${manifest.version}-${self.shortRev or self.dirtyShortRev or "unknown"}";
      forSystems =
        make:
        lib.genAttrs [
          "x86_64-linux"
          "aarch64-linux"
        ] (system: make nixpkgs.legacyPackages.${system});
      build = pkgs: pkgs.callPackage ./nix/package.nix { inherit version; };
      withPackage = module: { pkgs, ... }: {
        imports = [ module ];
        services.stasis.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      };
    in
    {
      packages = forSystems (pkgs: rec {
        stasis = build pkgs;
        default = stasis;
      });

      devShells = forSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            clippy
            dbus
            gzip
            rustc
            rustfmt
          ];
        };
      });

      overlays.default = final: _: { stasis = build final; };

      nixosModules = rec {
        stasis = withPackage ./nix/nixos.nix;
        default = stasis;
      };

      homeModules = rec {
        stasis = withPackage ./nix/home-manager.nix;
        default = stasis;
      };
    };
}
