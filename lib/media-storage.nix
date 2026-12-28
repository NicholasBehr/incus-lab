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
    sync = 1904;
    reader = 1905;
  };
  reader = role == "reader";
  check = if reader then "check-reader" else "check-writer";
  id = ids.${role};
  account = "media-${role}";
  extra =
    if role == "sync" then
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
  devices.data = {
    type = "disk";
    pool = "bulk";
    path = "/data";
    inherit source;
    readonly = if reader then "true" else "false";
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
    UMask = if role == "sync" then "0077" else "0027";
    ExecStartPre = [ "${mediaStoragePackage}/bin/media-storage ${check} ${project} ${source}" ];
  };
}
