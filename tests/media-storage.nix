let
  make = import ../lib/media-storage.nix "/test";
  prod = {
    project = "prod";
    type = "container";
    role = "reader";
  };
  reader = make prod;
  sync = make (prod // { role = "library"; });
  invalid = args: !(builtins.tryEval (make (prod // args))).success;
in
assert reader.devices == { };
assert (make (prod // { role = "radarr"; })).devices == { };
assert (make (prod // { role = "sonarr"; })).devices == { };
assert reader.accounts.users.media-reader.uid == 1905;
assert sync.serviceConfig.ExecStartPre == [ "/test/bin/media-storage check-writer prod library" ];
assert sync.serviceConfig.UMask == "0077";
assert
  sync.serviceConfig.SupplementaryGroups == [
    "media-radarr"
    "media-sonarr"
  ];
assert (make (prod // { role = "radarr"; })).accounts.groups.media-radarr.gid == 1901;
assert (make (prod // { role = "sonarr"; })).accounts.groups.media-sonarr.gid == 1902;
assert sync.accounts.groups.media-radarr.gid == 1901;
assert sync.accounts.groups.media-sonarr.gid == 1902;
assert sync.accounts.users.media-library.uid == 1904;
assert sync.devices.data.readonly == "false";
assert
  (make (
    prod
    // {
      project = "test";
      role = "library";
      source = "mc-library";
    }
  )).devices.data.source == "mc-library";
assert invalid { role = "unknown"; };
assert invalid { type = "virtual-machine"; };
assert invalid { project = "default"; };
assert invalid { project = "test"; };
assert invalid { source = "other"; };
assert invalid { source = "media"; };
assert invalid {
  project = "test";
  role = "library";
  source = "../library";
};
true
