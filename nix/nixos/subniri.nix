{self}: {
  config,
  lib,
  pkgs,
  ...
}: let
  cfg = config.services.subniri.resumeRestart;
  netmonCfg = config.services.subniri.netmon;
  inherit (lib) mkEnableOption mkIf mkMerge mkOption types;

  restartUnits = lib.escapeShellArgs cfg.units;
  restartUser = user: ''
    if ! ${pkgs.systemd}/bin/systemctl --machine=${lib.escapeShellArg "${user}@"} --user restart ${restartUnits}; then
      echo "Failed to restart Subniri user units for ${lib.escapeShellArg user}" >&2
    fi
  '';

  restartScript = pkgs.writeShellScript "subniri-resume-restart" ''
    ${lib.concatMapStringsSep "\n" restartUser cfg.users}
  '';
in {
  options.services.subniri.netmon = {
    enable = mkEnableOption ''
      the privileged per-process network accounting helper used by the task
      manager. It is D-Bus activated on demand, attaches eBPF probes while in
      use, and runs as a dedicated user with only CAP_BPF and CAP_PERFMON
    '';

    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.subniri-netmon;
      defaultText = lib.literalExpression "subniri.packages.\${pkgs.stdenv.hostPlatform.system}.subniri-netmon";
      description = "Package providing `subniri-netmon` and its D-Bus policy/activation files.";
    };
  };

  options.services.subniri.resumeRestart = {
    enable = mkEnableOption "restarting Subniri user services after system resume";

    users = mkOption {
      type = types.listOf types.str;
      default = [];
      example = ["michael"];
      description = "Users whose Subniri user services should be restarted after resume.";
    };

    units = mkOption {
      type = types.listOf types.str;
      default = ["polarbar.service" "avalaunch.service"];
      description = "User systemd units to restart after resume.";
    };

    sleepTargets = mkOption {
      type = types.listOf types.str;
      default = [
        "hibernate.target"
        "hybrid-sleep.target"
        "suspend-then-hibernate.target"
        "suspend.target"
      ];
      description = "System sleep targets that should trigger the resume restart hook.";
    };
  };

  config = mkMerge [
    {
      # The client supports one hidden-password conversation. Non-password and
      # multi-step support is not implemented; inherited PAM policy stays untouched.
      security.pam.services.frostguard.enable = lib.mkDefault true;
    }
    (mkIf netmonCfg.enable {
      # Installs the bus policy (only this user may own the name; anyone may
      # call it) and the activation file pointing at the unit below.
      services.dbus.packages = [netmonCfg.package];

      # Static rather than DynamicUser: the bus policy names this user, and it
      # must exist when the bus loads its configuration.
      users.users.subniri-netmon = {
        isSystemUser = true;
        group = "subniri-netmon";
        description = "Subniri network accounting helper";
      };
      users.groups.subniri-netmon = {};

      systemd.services.subniri-netmon = {
        description = "Subniri per-process network accounting";
        # No wantedBy: started by D-Bus activation, exits when idle.
        serviceConfig = {
          Type = "dbus";
          BusName = "de.icytv.subniri.NetMon";
          ExecStart = lib.getExe' netmonCfg.package "subniri-netmon";
          Restart = "on-failure";

          User = "subniri-netmon";
          Group = "subniri-netmon";
          AmbientCapabilities = ["CAP_BPF" "CAP_PERFMON"];
          CapabilityBoundingSet = ["CAP_BPF" "CAP_PERFMON"];
          NoNewPrivileges = true;

          # The probes are global; the helper itself needs no network, only the
          # (filesystem) system bus socket.
          PrivateNetwork = true;
          RestrictAddressFamilies = ["AF_UNIX"];
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          PrivateDevices = true;
          ProtectProc = "invisible";
          ProcSubset = "pid";
          ProtectKernelTunables = true;
          ProtectKernelModules = true;
          ProtectKernelLogs = true;
          ProtectControlGroups = true;
          ProtectClock = true;
          ProtectHostname = true;
          RestrictNamespaces = true;
          RestrictRealtime = true;
          RestrictSUIDSGID = true;
          LockPersonality = true;
          MemoryDenyWriteExecute = true;
          SystemCallArchitectures = "native";
          SystemCallFilter = ["@system-service" "bpf" "perf_event_open"];
          UMask = "0077";
        };
      };
    })
    (mkIf cfg.enable {
      assertions = [
        {
          assertion = cfg.users != [];
          message = "services.subniri.resumeRestart.users must contain at least one user.";
        }
        {
          assertion = cfg.units != [];
          message = "services.subniri.resumeRestart.units must contain at least one unit.";
        }
      ];

      systemd.services.subniri-resume-restart = {
        description = "Restart Subniri user services after resume";
        before = cfg.sleepTargets;
        wantedBy = cfg.sleepTargets;

        unitConfig.StopWhenUnneeded = true;

        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = "${pkgs.coreutils}/bin/true";
          ExecStop = restartScript;
        };
      };
    })
  ];
}
