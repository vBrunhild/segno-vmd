{
  lib,
  rustPlatform,
}:
rustPlatform.buildRustPackage {
  pname = "segno-vmd";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [../Cargo.toml ../Cargo.lock ../src];
  };

  cargoLock.lockFile = ../Cargo.lock;
}
