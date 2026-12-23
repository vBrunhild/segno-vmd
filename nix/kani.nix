# Kani is not in nixpkgs. Its compiler works only with the Rust toolchain that built it.
{
  lib,
  stdenv,
  fetchurl,
  autoPatchelfHook,
  zlib,
}: let
  target = "x86_64-unknown-linux-gnu";

  rustComponent = name: hash:
    fetchurl {
      url = "https://static.rust-lang.org/dist/2026-12-22/${name}-beta-${target}.tar.xz";
      inherit hash;
    };
in
  stdenv.mkDerivation {
    pname = "kani";
    version = "0.69.0";

    srcs = [
      (fetchurl {
        url = "https://github.com/model-checking/kani/releases/download/kani-0.69.0/kani-0.69.0-${target}.tar.gz";
        hash = "sha256-HhCF6nhMFTAnvAFgs3/FMO++utMXURWPKoBjaE3iPjU=";
      })
      (rustComponent "rustc" "sha256-MuOJ0qrFCX/2rWOYzm/COuHGpTlX08tpjvcl35Cs5/g=")
      (rustComponent "rust-std" "sha256-A0WYgaF52aww5d1RuAjMxINv/hcyZEH+2VkY6w8UHk4=")
      (rustComponent "cargo" "sha256-jVSTH6fMiqjA/KzTE2CccR1GbbcuEwPIGE7VzSIW390=")
      (rustComponent "rustc-dev" "sha256-b0zqLt7nMD0WJZ+gPMeQOCpNjd2ySSnuZSVRduEQTY0=")
    ];
    sourceRoot = ".";

    nativeBuildInputs = [autoPatchelfHook];
    buildInputs = [stdenv.cc.cc.lib zlib];

    # The driver expects the toolchain here.
    installPhase = ''
      mkdir -p $out/toolchain
      cp -r kani-0.69.0/. $out

      for component in *-beta-${target}/*/; do
        cp -r $component/. $out/toolchain
      done
      rm $out/toolchain/manifest.in

      # The driver chooses its mode by its name.
      ln -s kani-driver $out/bin/cargo-kani
    '';

    preFixup = "addAutoPatchelfSearchPath $out/toolchain/lib";

    meta.sourceProvenance = [lib.sourceTypes.binaryNativeCode];
  }
