{
  config,
  lib,
  pkgs,
  ...
}: let
  inherit (lib) mkOption types;

  cfg = config.services.segno-vmd;
  firecracker = pkgs.callPackage ./firecracker.nix {};

  configFile = pkgs.writeText "segno-vmd.json" (builtins.toJSON {
    inherit (cfg) user maxVms maxMemoryMib maxCpus;
    jailer = "${firecracker}/bin/jailer";
    firecracker = "${firecracker}/bin/firecracker";
  });
in {
  options.services.segno-vmd = {
    enable = lib.mkEnableOption "segno-vmd";

    package = mkOption {
      type = types.package;
      description = "The segno-vmd package. The module of the flake sets a default.";
    };

    user = mkOption {
      type = types.str;
      description = "The existing user who may connect. The module does not create it.";
    };

    maxVms = mkOption {
      type = types.ints.positive;
      description = "How many VMs may run at the same time.";
    };

    maxMemoryMib = mkOption {
      type = types.ints.positive;
      description = "The largest memory of one VM. An image that needs more does not start.";
    };

    maxCpus = mkOption {
      type = types.ints.between 1 32;
      description = "The largest CPU count of one VM. An image that needs more does not start.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [cfg.package];

    systemd.services.segno-vmd = {
      wantedBy = ["multi-user.target"];
      # Without a limit, because a stopped service cannot start any VM.
      startLimitIntervalSec = 0;
      serviceConfig = {
        ExecStart = "${cfg.package}/bin/segno-vmd serve ${configFile}";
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
