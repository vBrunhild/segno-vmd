# The root file system is `/dev/vda`, so the kernel must have all drivers built in.
# The kernel of nixpkgs has them as modules.
{pkgs}: let
  inherit (pkgs) busybox socat;
  kernel = pkgs.linuxKernel.kernels.linux_6_1;

  vmKernel = pkgs.linuxManualConfig {
    inherit (kernel) version src modDirVersion;
    configfile = pkgs.fetchurl {
      url = "https://raw.githubusercontent.com/firecracker-microvm/firecracker/v1.18.0/resources/guest_configs/microvm-kernel-ci-x86_64-6.1.config";
      hash = "sha256-FTyhtA8zEr+0C3WHtHHqVIqRX5j0gPDQiSoVN5V6IUc=";
    };
    allowImportFromDerivation = true;
  };

  init = pkgs.writeScript "init" ''
    #!${busybox}/bin/sh
    export PATH=${busybox}/bin:${socat}/bin
    mount -t proc proc /proc
    exec socat VSOCK-LISTEN:52,fork,reuseaddr EXEC:sh,stderr
  '';

  root = pkgs.runCommand "root.ext4" {nativeBuildInputs = [pkgs.e2fsprogs];} ''
    mkdir -p root/nix/store root/proc root/dev
    xargs cp -a -t root/nix/store < ${pkgs.closureInfo {rootPaths = [init];}}/store-paths
    ln -s ${init} root/init
    truncate -s 128M $out
    mkfs.ext4 -q -d root $out
  '';

  spec = pkgs.writeText "image.json" (builtins.toJSON {
    version = 1;
    kernel = "vmlinux";
    kernelArgs = "console=ttyS0 reboot=k panic=1 root=/dev/vda ro init=/init";
    memoryMib = 256;
    cpus = 1;
    readOnlyDisks = [
      {
        name = "root";
        file = "root.ext4";
      }
    ];
    writeDisks = [];
  });
in
  pkgs.runCommand "image-without-initrd" {} ''
    mkdir $out
    cp ${spec} $out/image.json
    cp ${vmKernel.dev}/vmlinux $out/vmlinux
    cp ${root} $out/root.ext4
  ''
