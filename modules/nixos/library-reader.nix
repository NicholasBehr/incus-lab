# Root manages the mount. The kernel restricts reads to the application uid.
{
  uid,
  gid,
  service,
}:
{ pkgs, ... }:
let
  keys = "/persist/library-reader";
  config = pkgs.writeText "reader.conf" ''
    [library]
    type = sftp
    host = media-library
    port = 2222
    user = media-reader
    key_file = ${keys}/identity
    known_hosts_file = ${keys}/known_hosts
    shell_type = none
    disable_hashcheck = true
  '';
in
{
  services.incusGuestPersistence.guardedServices = [ "library-reader" ];
  systemd.tmpfiles.rules = [ "d /data 0000 root root -" ];
  systemd.services.library-reader = {
    after = [ "service-tailscale-activate.service" ];
    unitConfig.ConditionPathExists = "${keys}/known_hosts";
    unitConfig.ConditionPathExistsGlob = "/sys/class/net/e*";
    path = [ pkgs.fuse3 ];
    serviceConfig = {
      Type = "notify";
      ExecStart = "${pkgs.rclone}/bin/rclone mount --config=${config} library:/ /data --read-only --allow-other --default-permissions --uid ${toString uid} --gid ${toString gid} --file-perms 0400 --dir-perms 0500 --vfs-cache-mode off --buffer-size 16M --dir-cache-time 5s";
      ExecStopPost = "-${pkgs.fuse3}/bin/fusermount3 -uz /data";
      Restart = "on-failure";
      RestartSec = 10;
    };
  };
  systemd.services.${service} = {
    bindsTo = [ "library-reader.service" ];
    after = [ "library-reader.service" ];
    serviceConfig.ExecStartPre = [
      "${pkgs.util-linux}/bin/findmnt -rn -M /data -t fuse.rclone -O ro"
      "${pkgs.coreutils}/bin/test -r /data/movies"
      "${pkgs.coreutils}/bin/test -r /data/tv"
    ];
  };
}
