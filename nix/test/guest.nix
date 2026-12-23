{pkgs}: let
  inherit (pkgs) busybox socat;
  kernel = pkgs.linuxPackages.kernel;

  modules = pkgs.makeModulesClosure {
    kernel = kernel.modules;
    firmware = pkgs.runCommand "no-firmware" {} "mkdir -p $out/lib/firmware";
    rootModules = ["virtio_mmio" "virtio_blk" "vmw_vsock_virtio_transport" "ext4"];
  };

  init = pkgs.writeScript "init" ''
    #!${busybox}/bin/sh
    export PATH=${busybox}/bin:${socat}/bin
    mkdir -p /proc /sys /dev /mnt /tmp
    mount -t proc proc /proc
    mount -t sysfs sys /sys
    mount -t devtmpfs dev /dev
    mount -t tmpfs tmp /tmp
    for module in virtio_mmio virtio_blk vmw_vsock_virtio_transport ext4; do
      modprobe "$module"
    done
    # The driver can find the disks after modprobe returns.
    while [ ! -b /dev/vdb ]; do sleep 0.1; done
    mount /dev/vdb /mnt
    echo GUEST-READY
    exec socat VSOCK-LISTEN:52,fork,reuseaddr EXEC:sh,stderr
  '';

  initrd = pkgs.makeInitrd {
    contents = [
      {
        object = init;
        symlink = "/init";
      }
      {
        object = "${modules}/lib/modules";
        symlink = "/lib/modules";
      }
    ];
  };

  disk = name:
    pkgs.runCommand "${name}.ext4" {nativeBuildInputs = [pkgs.e2fsprogs];} ''
      mkdir root
      echo ${name} > root/name
      truncate -s 16M $out
      mkfs.ext4 -q -d root $out
    '';

  spec = pkgs.writeText "image.json" (builtins.toJSON {
    version = 1;
    kernel = "vmlinux";
    initrd = "initrd";
    kernelArgs = "console=ttyS0 reboot=k panic=1";
    memoryMib = 256;
    cpus = 1;
    readOnlyDisks = [
      {
        name = "base";
        file = "base.ext4";
      }
    ];
    writeDisks = [
      {
        name = "data";
        file = "data.ext4";
      }
    ];
  });
in
  # Copies, because an import refuses links.
  pkgs.runCommand "boot-image" {} ''
    mkdir $out
    cp ${spec} $out/image.json
    cp ${kernel.dev}/vmlinux $out/vmlinux
    cp ${initrd}/initrd $out/initrd
    cp ${disk "base"} $out/base.ext4
    cp ${disk "data"} $out/data.ext4
  ''
