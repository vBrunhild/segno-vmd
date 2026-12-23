{
  pkgs,
  module,
}:
pkgs.testers.runNixOSTest {
  name = "segno-vmd";

  nodes.machine = {
    lib,
    pkgs,
    ...
  }: let
    guest-run = pkgs.writers.writePython3Bin "guest-run" {} (builtins.readFile ./guest-run.py);
  in {
    imports = [module];

    virtualisation = {
      memorySize = 3072;
      cores = 2;
      # For the images and the disks of `large`.
      diskSize = 4096;
    };

    users.users.segno.isNormalUser = true;
    users.users.other.isNormalUser = true;
    # The configuration must refuse this user, because a VM can have the same ID.
    users.users.vm-range = {
      isSystemUser = true;
      uid = 1879048192; # 0x70000000
      group = "nogroup";
    };

    environment.systemPackages = [pkgs.curl pkgs.python3 pkgs.socat pkgs.strace guest-run];

    environment.etc = {
      "boot-image".source = import ./guest.nix {inherit pkgs;};
      "boot-image-without-initrd".source = import ./guest-without-initrd.nix {inherit pkgs;};
    };

    services.segno-vmd = {
      enable = true;
      user = "segno";
      maxVms = 2;
      maxMemoryMib = 256;
      maxCpus = 1;
    };

    # The test imports the first images before the service runs.
    systemd.services.segno-vmd.wantedBy = lib.mkForce [];
  };

  testScript = builtins.readFile ./script.py;
}
