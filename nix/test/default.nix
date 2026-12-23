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
    guest = import ./guest.nix {inherit pkgs;};

    boot = {
      inherit (guest) kernel initrd kernelArgs;
      readOnlyDisks = [
        {
          name = "base";
          path = guest.base;
        }
      ];
      writeDisks = [
        {
          name = "data";
          path = guest.data;
        }
      ];
      memoryMib = 256;
      cpus = 1;
    };

    guest-run = pkgs.writers.writePython3Bin "guest-run" {} (builtins.readFile ./guest-run.py);

    make-snapshot = pkgs.writeShellApplication {
      name = "make-snapshot";
      runtimeInputs = [pkgs.curl pkgs.jq guest-run];
      text = builtins.readFile ./make-snapshot.sh;
    };
  in {
    imports = [module];

    virtualisation = {
      memorySize = 3072;
      cores = 2;
      # For the snapshot and the bad copies of the image files.
      diskSize = 4096;
    };

    users.users.segno.isNormalUser = true;
    users.users.other.isNormalUser = true;

    environment.systemPackages = [pkgs.curl pkgs.python3 pkgs.socat guest-run make-snapshot];

    services.segno-vmd = {
      enable = true;
      user = "segno";
      maxVms = 2;
      images = {
        inherit boot;
        warm =
          boot
          // {
            writeDisks = [
              {
                name = "data";
                path = "/var/lib/fixtures/data";
              }
            ];
            snapshot = {
              state = "/var/lib/fixtures/state";
              memory = "/var/lib/fixtures/memory";
            };
          };
        broken = boot // {kernel = pkgs.writeText "not-a-kernel" "This is not a kernel.\n";};
      };
    };

    # The test makes the snapshot first, then it starts the service.
    systemd.services.segno-vmd.wantedBy = lib.mkForce [];
  };

  testScript = builtins.readFile ./script.py;
}
