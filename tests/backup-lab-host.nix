# Disposable NixOS Incus host for backup integration tests. This host lives
# only as a VM in the outer Incus test project; its inner prod is synthetic.
{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
{
  imports = [
    (modulesPath + "/virtualisation/incus-virtual-machine.nix")
    ../modules/nixos/incus.nix
    ../modules/nixos/backup-guests.nix
    ../modules/nixos/incus-events.nix
    ../modules/nixos/networking/incus.nix
    ../hosts/incus-lab/incus.nix
  ];

  services.incusEvents = {
    enable = true;
    testCAFile = "/var/lib/kafka-test.pem";
    releaseListener = true;
  };

  # Only count fixed local wake-ups. No real GitHub credentials or downloads.
  systemd.services.guest-image-sync = {
    serviceConfig.Type = "oneshot";
    script = ''
      echo sync >> /run/release-sync-count
      test ! -e /run/release-sync-fail
    '';
  };

  networking = {
    hostName = "backup-guests-lab";
    hostId = "bacc001a";
    nftables.enable = true;
  };
  time.timeZone = "Europe/Zurich";
  system.stateVersion = "26.11";
  boot.supportedFilesystems = [ "zfs" ];

  virtualisation.incus.preseed = {
    # The real host preseed uses existing fast/incus and bulk/incus datasets.
    # Incus creates these two loop-backed ZFS pools on this VM's disposable disk.
    storage_pools = lib.mkForce [
      {
        name = "fast";
        driver = "zfs";
        config.size = "8GiB";
      }
      {
        name = "bulk";
        driver = "zfs";
        config.size = "4GiB";
      }
    ];
  };

  # Keep the real bridge policy but avoid the outer test project subnet.
  lab.network.guestBridges.incusbr0 = {
    ipv4 = lib.mkForce "10.78.0.1/24";
    ipv6 = lib.mkForce "fd77:1ab1::1/64";
  };

  # There is no boot-time bulk import: Incus creates both lab pools itself.
  systemd = {
    services.incus = {
      requires = lib.mkForce [ "apparmor.service" ];
      after = lib.mkForce [ "apparmor.service" ];
    };
    # Tests provision credentials and explicitly trigger each unit.
    timers = {
      backup-guests.wantedBy = lib.mkForce [ ];
      backup-guests-verify.wantedBy = lib.mkForce [ ];
      backup-guests-maintain.wantedBy = lib.mkForce [ ];
    };
  };

  # Host /persist is deliberately out of the service archive boundary. The
  # disk image keeps lab state without the production root-rollback mechanism.
  environment = {
    etc."incus-backup-synthetic-host-lab".text = "Disposable nested host; no real production data.\n";
    persistence."/persist".enable = lib.mkForce false;
    systemPackages = with pkgs; [
      (pkgs.callPackage ../packages/backup-guests/package.nix { })
      (pkgs.callPackage ../packages/deploy-guest/package.nix { })
      # The disposable host has no host persistence mount or operator credentials.
      ((import ../modules/nixos/enrollment-cli.nix { inherit pkgs lib; })
        (pkgs.writeShellScriptBin "enroll-service" "test \"$EUID\" = 0 && test -f /etc/incus-backup-synthetic-host-lab && test \"$1\" = list")
        config.services.serviceEnrollment.providers
      )
      (pkgs.writeShellScriptBin "backup-enroll-relay" ''
        exec ${pkgs.callPackage ../packages/service-manager/package.nix { }}/bin/backup-enroll-relay "$@"
      '')
      borgbackup
      cargo
      findutils
      gcc
      git
      jq
      (python3.withPackages (ps: [ ps.confluent-kafka ]))
      rustc
      zfs
    ];
  };

  services = {
    incusBackup = {
      enable = true;
      package = pkgs.callPackage ../packages/backup-guests/package.nix { };
      repository = "ssh://borg@10.78.0.3/./repo";
      passphraseFile = "/root/borg-passphrase";
      sshKeyFile = "/root/borg-backup-key";
      knownHostsFile = "/root/borg-known-hosts";
      maintenance = {
        enable = true;
      };
    };
    incusExclusiveVirtiofs.services = [
      {
        project = "prod";
        instance = "hostlab-restore-virtual-machine";
      }
    ];
  };
}
