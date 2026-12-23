{
  description = "segno-vmd";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = {
    self,
    nixpkgs,
  }: let
    system = "x86_64-linux";
    pkgs = nixpkgs.legacyPackages.${system};
    package = pkgs.callPackage ./nix/package.nix {};
    kani = pkgs.callPackage ./nix/kani.nix {};
  in {
    packages.${system}.default = package;

    devShells.${system}.default = pkgs.mkShell {
      packages = with pkgs; [
        bacon
        cargo
        cargo-tarpaulin
        clippy
        kani
        rust-analyzer
        rustc
        rustfmt
      ];

      RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
    };

    nixosModules.default = import ./nix/module.nix;

    checks.${system} = {
      inherit package;

      clippy = package.overrideAttrs (old: {
        pname = "segno-vmd-clippy";
        nativeBuildInputs = old.nativeBuildInputs ++ [pkgs.clippy];
        buildPhase = "cargo clippy --all-targets --offline -- --deny warnings";
        installPhase = "touch $out";
        doCheck = false;
      });

      format = package.overrideAttrs (old: {
        pname = "segno-vmd-format";
        nativeBuildInputs = old.nativeBuildInputs ++ [pkgs.rustfmt];
        buildPhase = "cargo fmt --check";
        installPhase = "touch $out";
        doCheck = false;
      });

      kani = package.overrideAttrs (old: {
        pname = "segno-vmd-kani";
        nativeBuildInputs = old.nativeBuildInputs ++ [kani];
        buildPhase = "cargo kani";
        installPhase = "touch $out";
        doCheck = false;
      });

      vm = import ./nix/test {
        inherit pkgs;
        module = self.nixosModules.default;
      };
    };
  };
}
