# The Incus volume is attached only to the library owner. Clients get a
# single SSHFS mount so link(2) never crosses a mount boundary.
{ role, storage }:
{ pkgs, lib, ... }:
let
  owner = role == "media-library";
  keys = "/persist/library-keys";
  tool = "${storage}/bin/media-storage";
  ssh = pkgs.openssh;
  config = pkgs.writeText "library-sshd.conf" ''
    ListenAddress 127.0.0.1
    Port 2222
    HostKey ${keys}/identity
    AuthorizedKeysFile ${keys}/%u
    AllowUsers media-radarr media-sonarr media-reader
    AuthenticationMethods publickey
    PasswordAuthentication no
    KbdInteractiveAuthentication no
    PermitRootLogin no
    DisableForwarding yes
    PermitTTY no
    PermitUserRC no
    Subsystem sftp internal-sftp
    Match User media-radarr,media-sonarr
      ForceCommand internal-sftp -u 0027 -P setstat,fsetstat,lsetstat,symlink
    Match User media-radarr
      ChrootDirectory /data/movies
    Match User media-sonarr
      ChrootDirectory /data/tv
    Match User media-reader
      ChrootDirectory /run/library-view
      ForceCommand internal-sftp -R
  '';
  mountOptions = lib.concatStringsSep "," [
    "IdentityFile=${keys}/identity"
    "UserKnownHostsFile=${keys}/known_hosts"
    "GlobalKnownHostsFile=/dev/null"
    "IdentitiesOnly=yes"
    "StrictHostKeyChecking=yes"
    "BatchMode=yes"
    "ConnectTimeout=10"
    "ServerAliveInterval=5"
    "ServerAliveCountMax=3"
    "reconnect"
    "allow_other"
    "default_permissions"
    # Arr calls ftruncate(0) after opening its write probe. Reopen with
    # O_TRUNC so SFTP can keep denying SETSTAT/FSETSTAT on hardlinks.
    "workaround=truncate"
    "noexec"
    "nosuid"
    "nodev"
  ];
in
{
  services.guestHealth.checks.library = [
    tool
    "health"
    role
  ];
  services.incusGuestPersistence.guardedServices = [
    (if owner then "library-sftp" else "library-mount")
  ];
  services.serviceTailscale.tcpForwards = lib.optionalAttrs owner {
    "2222" = "tcp://127.0.0.1:2222";
  };
  users = lib.mkIf owner {
    users = {
      sshd = {
        isSystemUser = true;
        group = "sshd";
      };
    }
    // lib.genAttrs [ "media-radarr" "media-sonarr" "media-reader" ] (user: {
      uid =
        {
          media-radarr = 1901;
          media-sonarr = 1902;
          media-reader = 1905;
        }
        .${user};
      isSystemUser = true;
      group = user;
      home = "/";
      hashedPassword = "*";
      shell = pkgs.bashInteractive;
    });
    groups.sshd = { };
    groups.media-reader.gid = 1905;
  };
  environment.systemPackages = [
    ssh
    (pkgs.writeShellScriptBin "library-pair" ''
      set -eu
      export PATH=${
        lib.makeBinPath [
          ssh
          pkgs.systemd
        ]
      }
      systemctl is-active --quiet media-state
      /run/current-system/sw/bin/guest-state status >/dev/null
      /run/current-system/sw/bin/enroll-service status tailscale >/dev/null
      exec ${tool} pair ${role} "$@"
    '')
  ];
  systemd.services.media-state = {
    path = [ ssh ];
    serviceConfig.ExecStart = lib.mkAfter [
      "${pkgs.coreutils}/bin/install -d -m 0711 ${keys}"
      "${tool} pair ${role} init"
    ];
  };
  systemd.services.library-sftp = lib.mkIf owner {
    wantedBy = [ "multi-user.target" ];
    after = [
      "media-state.service"
      "${role}.service"
    ];
    requires = [ "media-state.service" ];
    unitConfig.ConditionPathExistsGlob = "/sys/class/net/e*";
    serviceConfig = {
      ExecStartPre = [ "${tool} check-service" ];
      RuntimeDirectory = "library-view";
      BindReadOnlyPaths = [
        "/data/movies/media/movies:/run/library-view/movies"
        "/data/tv/media/tv:/run/library-view/tv"
      ];
      ExecStart = "${ssh}/bin/sshd -Def ${config}";
      Restart = "on-failure";
      RestartSec = 10;
    };
  };
  systemd.services.library-mount = lib.mkIf (!owner) {
    wantedBy = [ "multi-user.target" ];
    after = [
      "media-state.service"
      "service-tailscale-activate.service"
    ];
    requires = [ "media-state.service" ];
    before = [ "${role}.service" ];
    unitConfig = {
      ConditionPathExistsGlob = "/sys/class/net/e*";
      ConditionPathExists = "${keys}/known_hosts";
    };
    path = [
      ssh
      pkgs.fuse3
    ];
    serviceConfig = {
      Type = "forking";
      ExecStart = "${pkgs.sshfs}/bin/sshfs media-${role}@media-library:/ /data -p 2222 -o ${mountOptions}";
      ExecStopPost = "-${pkgs.util-linux}/bin/umount -l /data";
      Restart = "always";
      RestartSec = 10;
      TimeoutStartSec = 30;
    };
  };
  systemd.tmpfiles.rules = lib.optional (!owner) "d /data 0000 root root -";
}
