let
  make = import ../lib/media-storage.nix;
  library = make "library";
  scheduledMinor =
    name:
    let
      spec = import ../guests/${name}/deployment.nix;
    in
    spec.upgrade == {
      mode = "automatic";
      allow = "minor";
    }
    && spec.backup.mode == "scheduled"
    && builtins.elem "night" spec.backup.windows;
in
assert builtins.all scheduledMinor [
  "media-library"
  "radarr"
  "sonarr"
  "prowlarr"
  "recyclarr"
];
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
