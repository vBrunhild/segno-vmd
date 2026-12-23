{
  linkFarm,
  cbmc,
  kissat,
  crane,
  rust-bin,
  src,
}: let
  pin = (fromTOML (builtins.readFile "${src}/rust-toolchain.toml")).toolchain;

  toolchain = rust-bin.fromRustupToolchain (pin // {profile = "minimal";});
  craneLib = crane.overrideToolchain toolchain;

  rustSource = toolchain.passthru.availableComponents.rust-src;
in
  craneLib.mkCargoDerivation {
    inherit src;
    pname = "kani";

    cargoArtifacts = null;
    doInstallCargoArtifacts = false;

    cargoVendorDir = craneLib.vendorMultipleCargoDeps {
      cargoLockList = [
        "${src}/Cargo.lock"
        "${rustSource}/lib/rustlib/src/rust/library/Cargo.lock"
      ];
    };

    nativeBuildInputs = [cbmc kissat];

    RUSTUP_TOOLCHAIN = pin.channel;
    RUSTUP_HOME = linkFarm "kani-rustup-home" {"toolchains/${pin.channel}" = toolchain;};

    buildPhaseCargoCommand = "cargo run --package build-kani -- bundle";

    installPhaseCommand =
      # bash
      ''
        mkdir $out
        tar --extract --file kani-*.tar.gz --strip-components 1 --directory $out

        ln -s ${toolchain} $out/toolchain
        ln -s kani-driver $out/bin/cargo-kani
      '';
  }
