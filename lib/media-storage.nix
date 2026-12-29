role:
let
  ids = {
    radarr = 1901;
    sonarr = 1902;
    library = 1904;
    reader = 1905;
  };
  id = ids.${role};
  account = "media-${role}";
  extra =
    if role == "library" then
      [
        "radarr"
        "sonarr"
      ]
    else
      [ ];
in
assert builtins.hasAttr role ids;
{
  accounts = {
    users.${account} = {
      isSystemUser = true;
      uid = id;
      group = account;
    };
    groups = builtins.listToAttrs (
      map (name: {
        name = "media-${name}";
        value.gid = ids.${name};
      }) ([ role ] ++ extra)
    );
  };
  serviceConfig = {
    User = account;
    Group = account;
    SupplementaryGroups = map (name: "media-${name}") extra;
    UMask = if role == "library" then "0077" else "0027";
  };
}
