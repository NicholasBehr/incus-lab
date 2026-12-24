# Extend only the synthetic backup host. The second generation changes
# userspace, the third changes the kernel command line.
{ backupLab, variant }:
(backupLab.extendModules {
  modules = [
    ../modules/nixos/incus-host/platform.nix
    (
      {
        config,
        lib,
        pkgs,
        ...
      }:
      {
        networking.hostName = lib.mkForce "backup-guests-lab";
        boot.extraModprobeConfig = "options zfs zfs_arc_max=100663296";
        swapDevices = [
          {
            device = "/swapfile";
            size = 3072;
          }
        ];
        environment.etc."incus-host.json".text = builtins.toJSON {
          host = config.networking.hostName;
          pools = [
            "fast"
            "bulk"
          ];
        };
        environment.etc."fleet-generation".text = variant;
        # Exercise dispatch without contacting a real release service. The
        # test driver supplies a locally built generation for this receipt.
        systemd.services."incus-host-auto@" = {
          serviceConfig.Type = "oneshot";
          serviceConfig.ExecStart = "${pkgs.bash}/bin/bash -c 'echo %i > /run/auto-since'";
        };
        systemd.services.incus-host-resume.after = [ "fleet-fixture.service" ];
        boot.kernelParams =
          lib.optional (builtins.elem variant [
            "boot"
            "failed"
            "isolated"
          ]) "fleet.fixture=boot"
          ++ lib.optional (variant == "rescue") "systemd.unit=emergency.target";
        system.activationScripts.fleet-failure =
          lib.mkIf
            (builtins.elem variant [
              "failed"
              "failedlive"
            ])
            {
              text = "echo simulated activation failure >&2; false";
            };
        networking.nftables.tables.fleet-test = lib.mkIf (variant == "isolated") {
          family = "inet";
          content = "chain output { type filter hook output priority -100; policy accept; tcp dport 22 counter drop; }";
        };
        systemd.services.fleet-fixture = {
          wantedBy = [ "multi-user.target" ];
          after = [ "incus-preseed.service" ];
          serviceConfig.Type = "oneshot";
          serviceConfig.RemainAfterExit = true;
          script = ''
            mkdir -p /persist
            for path in /persist /nix; do
              ${pkgs.util-linux}/bin/mountpoint -q "$path" || ${pkgs.util-linux}/bin/mount --bind "$path" "$path"
            done
          '';
        };
      }
    )
  ];
}).config.system.build.toplevel
