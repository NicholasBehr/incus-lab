# External storage only. Never merge this into the owned persistence set.
mediaStoragePackage:
{
  project,
  role,
  type,
  source ? "library",
}:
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
assert type == "container";
assert builtins.hasAttr role ids;
assert
  (project == "prod" && source == "library")
  || (project == "test" && source != "library" && builtins.match "[a-zA-Z0-9-]+" source != null);
{
  devices =
    if role != "library" then
      { }
    else
      {
        data = {
          type = "disk";
          pool = "bulk";
          path = "/data";
          inherit source;
          readonly = "false";
        };
      };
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
    ExecStartPre =
      if role == "library" then
        [ "${mediaStoragePackage}/bin/media-storage check-writer ${project} ${source}" ]
      else
        [ ];
  };
}
