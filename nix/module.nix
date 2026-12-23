{
  config,
  lib,
  pkgs,
  ...
}: let
  inherit (lib) mkOption types;

  cfg = config.services.segno-vmd;
  firecracker = pkgs.callPackage ./firecracker.nix {};

  # A list, because the order of the disks is the order in the guest.
  disks = mkOption {
    type = types.listOf (types.submodule {
      options = {
        name = mkOption {type = types.str;};
        path = mkOption {type = types.path;};
      };
    });
    default = [];
  };

  image = types.submodule {
    options = {
      kernel = mkOption {type = types.path;};
      initrd = mkOption {type = types.path;};
      kernelArgs = mkOption {type = types.str;};
      readOnlyDisks = disks;
      writeDisks = disks;
      memoryMib = mkOption {type = types.ints.positive;};
      cpus = mkOption {type = types.ints.between 1 32;};
      snapshot = mkOption {
        type = types.nullOr (types.submodule {
          options = {
            state = mkOption {type = types.path;};
            memory = mkOption {type = types.path;};
          };
        });
        default = null;
      };
    };
  };

  configFile = pkgs.writeText "segno-vmd.json" (builtins.toJSON {
    inherit (cfg) user maxVms images;
    jailer = "${firecracker}/bin/jailer";
    firecracker = "${firecracker}/bin/firecracker";
  });
in {
  options.services.segno-vmd = {
    enable = lib.mkEnableOption "segno-vmd";

    package = mkOption {
      type = types.package;
      default = pkgs.callPackage ./package.nix {};
      defaultText = lib.literalExpression "pkgs.callPackage ./package.nix {}";
    };

    user = mkOption {
      type = types.str;
      description = "The existing user who may connect. The module does not create it.";
    };

    maxVms = mkOption {
      type = types.ints.positive;
      description = "How many VMs may run at the same time.";
    };

    images = mkOption {
      type = types.attrsOf image;
      default = {};
      description = "The images that `start` can name.";
    };
  };

  config = lib.mkIf cfg.enable {
    systemd.services.segno-vmd = {
      wantedBy = ["multi-user.target"];
      # Without a limit, because a stopped service cannot start any VM.
      startLimitIntervalSec = 0;
      serviceConfig = {
        ExecStart = "${cfg.package}/bin/segno-vmd ${configFile}";
        Restart = "always";
        RestartSec = 1;
        Delegate = true;
        DelegateSubgroup = "supervisor";
        # The default would stop all VMs when one runs out of memory.
        OOMPolicy = "continue";
        RuntimeDirectory = "segno-vmd";
        StateDirectory = "segno-vmd";
        StateDirectoryMode = "0700";
        PrivateMounts = true;
        DevicePolicy = "closed";
        # The jailer creates /dev/net/tun. Firecracker must not open it.
        DeviceAllow = ["/dev/kvm rwm" "/dev/net/tun m" "/dev/urandom m" "/dev/userfaultfd m"];
        CapabilityBoundingSet = ["CAP_SYS_ADMIN" "CAP_MKNOD" "CAP_CHOWN" "CAP_SETUID" "CAP_SETGID" "CAP_DAC_OVERRIDE"];
        NoNewPrivileges = true;
        # ProtectControlGroups and ProcSubset would break the jailer.
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectProc = "invisible";
        PrivateTmp = true;
        PrivateNetwork = true;
        IPAddressDeny = "any";
        RestrictAddressFamilies = ["AF_UNIX"];
        RestrictNamespaces = ["mnt"];
        RestrictSUIDSGID = true;
        RestrictRealtime = true;
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        ProtectClock = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        RemoveIPC = true;
        SystemCallArchitectures = "native";
        SystemCallFilter = ["@system-service" "@mount"];
      };
    };
  };
}
