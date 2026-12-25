{
  lib,
  coreutils,
  craneLib,
  makeBinaryWrapper,
}:
craneLib.buildPackage {
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [../Cargo.toml ../Cargo.lock ../src];
  };

  nativeBuildInputs = [makeBinaryWrapper];

  # `sudo` can keep the `PATH` of the user.
  postInstall = ''
    wrapProgram $out/bin/segno-vmd --set PATH ${coreutils}/bin
  '';

  meta = {
    license = lib.licenses.mit;
    mainProgram = "segno-vmd";
  };
}
