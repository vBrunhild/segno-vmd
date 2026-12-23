# The official prebuilt release. The nixpkgs build does not work here: it needs libraries
# that are not in the jail, and Firecracker has default seccomp filters only for musl builds.
{
  stdenvNoCC,
  fetchurl,
}:
stdenvNoCC.mkDerivation {
  pname = "firecracker-release";
  version = "1.18.0";

  src = fetchurl {
    url = "https://github.com/firecracker-microvm/firecracker/releases/download/v1.18.0/firecracker-v1.18.0-x86_64.tgz";
    hash = "sha256-GsjuyGbdXuoU7+z2Mj4isj7qJAVFRTOKWzS8W8pmI80=";
  };

  dontFixup = true;

  # A copy and not a symlink: the jailer resolves the path and uses the file name in the jail path.
  installPhase = ''
    install -D -m755 firecracker-v1.18.0-x86_64 $out/bin/firecracker
    install -D -m755 jailer-v1.18.0-x86_64 $out/bin/jailer
  '';
}
