{
  description = "segno-vmd";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
  };

  outputs = {
    self,
    nixpkgs,
    crane,
  }: let
    packageFor = pkgs:
      pkgs.callPackage ./nix/package.nix {craneLib = crane.mkLib pkgs;};

    system = "x86_64-linux";
    pkgs = nixpkgs.legacyPackages.${system};
    craneLib = crane.mkLib pkgs;
    package = packageFor pkgs;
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

    nixosModules.default = {
      lib,
      pkgs,
      ...
    }: {
      imports = [./nix/module.nix];

      services.segno-vmd.package = lib.mkDefault (packageFor pkgs);
    };

    checks.${system} = {
      inherit package;

      clippy = craneLib.cargoClippy {
        inherit (package) src cargoArtifacts;
        cargoClippyExtraArgs = "--all-targets -- --deny warnings";
      };

      format = craneLib.cargoFmt {inherit (package) src;};

      kani = craneLib.mkCargoDerivation {
        inherit (package) src;
        pnameSuffix = "-kani";
        # Kani cannot use dependencies that `rustc` built.
        cargoArtifacts = null;
        nativeBuildInputs = [kani];
        buildPhaseCargoCommand = "cargo kani";
        doInstallCargoArtifacts = false;
      };

      vm = import ./nix/test {
        inherit pkgs;
        module = self.nixosModules.default;
      };
    };
  };
}
