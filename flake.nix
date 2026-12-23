{
  description = "segno-vmd";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    kani-src = {
      url = "git+https://github.com/model-checking/kani?ref=refs/tags/kani-0.69.0&submodules=1&shallow=1";
      flake = false;
    };
    kissat-src = {
      url = "github:arminbiere/kissat/rel-4.0.1";
      flake = false;
    };
  };

  outputs = {
    self,
    nixpkgs,
    crane,
    rust-overlay,
    kani-src,
    kissat-src,
  }: let
    packageFor = pkgs:
      pkgs.callPackage ./nix/package.nix {craneLib = crane.mkLib pkgs;};

    system = "x86_64-linux";
    pkgs = nixpkgs.legacyPackages.${system};
    craneLib = crane.mkLib pkgs;
    package = packageFor pkgs;
    kissat = pkgs.kissat.overrideAttrs {
      version = "4.0.1";
      src = kissat-src;
    };
    kani = pkgs.callPackage ./nix/kani.nix {
      inherit kissat;
      crane = craneLib;
      rust-bin = rust-overlay.lib.mkRustBin {} pkgs;
      src = kani-src;
    };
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
