# The release directory has already been assembled by the CI preparation job.
# Import those exact bytes into a disposable Incus host, never a rebuilt root.
{
  pkgs,
  guest,
  release,
}:
let
  artifact =
    if pkgs.lib.isDerivation release then
      release
    else
      builtins.path {
        path = release;
        name = "guest-release";
      };
in
assert builtins.elem guest [
  "t3code"
  "paperless"
  "immich"
  "jellyfin"
  "nextcloud"
  "home-assistant"
  "kafka"
  "prowlarr"
  "radarr"
  "sonarr"
  "media-library"
  "recyclarr"
];
pkgs.testers.runNixOSTest {
  name = "offline-${guest}";
  nodes.machine = {
    networking.hostId = "c1c10001";
    networking.nftables.enable = true;
    boot.supportedFilesystems = [ "zfs" ];
    boot.extraModprobeConfig = "options zfs zfs_arc_max=536870912";
    virtualisation = {
      incus = {
        enable = true;
        package = pkgs.callPackage ../modules/nixos/incus-package.nix { };
      };
      memorySize = 8192;
      cores = 4;
      diskSize = 40960;
      additionalPaths = [
        artifact
        ./guest-offline.sh
      ];
    };
    environment.etc."incus-backup-synthetic-host-lab".text = "Disposable release validation VM\n";
    environment.systemPackages = [
      pkgs.jq
      pkgs.openssl
    ];
  };
  testScript = ''
    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.wait_for_unit("incus.service")
    machine.succeed("incus storage create fast zfs size=24GiB")
    machine.succeed("incus project create test")
    machine.succeed("cd ${artifact} && sha256sum -c SHA256SUMS")
    print(machine.succeed("bash ${./guest-offline.sh} ${guest} ${artifact}", timeout=1200))
  '';
}
