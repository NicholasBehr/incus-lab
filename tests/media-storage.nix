let
  make = import ../lib/media-storage.nix;
  library = make "library";
in
assert (make "reader").accounts.users.media-reader.uid == 1905;
assert (make "radarr").serviceConfig.Group == "media-radarr";
assert (make "sonarr").serviceConfig.Group == "media-sonarr";
assert library.serviceConfig.UMask == "0077";
assert
  library.serviceConfig.SupplementaryGroups == [
    "media-radarr"
    "media-sonarr"
  ];
assert !(builtins.tryEval (make "unknown")).success;
true
