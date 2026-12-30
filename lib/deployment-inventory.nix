# Experimental, data-only deployment contract. Nothing here applies changes.
{ lib, services }:
declaration:
let
  inherit (lib) types;
  field = type: lib.mkOption { inherit type; };
  optional = type: default: lib.mkOption { inherit type default; };
  record = options: types.submodule { inherit options; };
  positive = types.ints.between 1 2147483647;
  name = types.strMatching "[a-z]([a-z0-9-]{0,61}[a-z0-9])?";
  upgrade = optional (types.enum [
    "manual"
    "patch"
    "minor"
  ]) "manual";
  disk = types.strMatching "/dev/disk/by-id/[A-Za-z0-9][A-Za-z0-9._+-]*";
  incusLayout = record {
    nvmeIds = field (types.listOf disk);
    hddIds = field (types.listOf disk);
    espSize = field (types.strMatching "[1-9][0-9]*[MG]");
  };
  budget = record {
    memoryMiB = field positive;
    cpu = field positive;
    diskMiB = field (record {
      fast = field positive;
      bulk = field positive;
    });
  };
  host = record {
    hostname = field name;
    system = field (
      types.enum [
        "incus"
        "gateway"
      ]
    );
    install = field (record {
      zfs = optional (types.nullOr incusLayout) null;
      gatewayDisk = optional (types.nullOr (
        types.enum [
          "/dev/sda"
          "/dev/vda"
        ]
      )) null;
    });
    budget = optional (types.nullOr budget) null;
    backupConnections = optional positive 1;
    inherit upgrade;
  };
  volume = {
    pool = optional (types.enum [
      "fast"
      "bulk"
    ]) "fast";
    sizeMiB = field positive;
  };
  backup = record {
    windows = field (
      types.listOf (
        types.enum [
          "night"
          "morning"
          "afternoon"
          "evening"
        ]
      )
    );
    retention = field (types.attrsOf positive);
  };
  guest = record {
    inherit upgrade;
    name = field name;
    host = field name;
    service = field (types.enum (builtins.attrNames services));
    cpu = field positive;
    memoryMiB = field positive;
    rootMiB = field positive;
    volumes = field (record {
      persist = optional (record volume) { sizeMiB = 4096; };
      data = optional (types.nullOr (record (volume // { backup = optional types.bool true; }))) null;
    });
    backup = field backup;
  };
  inventory =
    (lib.evalModules {
      modules = [
        {
          options = {
            schema = field (types.enum [ 1 ]);
            project = field (
              types.enum [
                "prod"
                "test"
              ]
            );
            hosts = field (types.attrsOf host);
            guests = field (types.attrsOf guest);
          };
        }
        { config = declaration; }
      ];
    }).config;
  inherit (inventory)
    hosts
    guests
    schema
    project
    ;
  unique = values: lib.length (lib.unique values) == lib.length values;
  require = condition: message: if condition then true else throw "Deployment inventory: ${message}";
  hostValid =
    id: h:
    let
      inherit (h.install) zfs gatewayDisk;
    in
    if h.system == "gateway" then
      require (gatewayDisk != null && zfs == null && h.budget == null) "${id} needs just a gateway disk"
    else
      require (
        zfs != null && gatewayDisk == null && h.budget != null
      ) "${id} needs an Incus layout and budget"
      && require (
        lib.length zfs.nvmeIds == 4 && lib.length zfs.hddIds == 3 && unique (zfs.nvmeIds ++ zfs.hddIds)
      ) "${id} requires seven distinct disk IDs for the current layout";
  guestValid =
    id: g:
    let
      svc = services.${g.service};
      inherit (g.volumes) persist data;
      inherit (g.backup) windows retention;
    in
    require (hosts ? ${g.host} && hosts.${g.host}.system == "incus") "${id} requires an Incus host"
    && require (
      g.memoryMiB >= svc.memoryMiB && g.rootMiB >= svc.rootMiB && persist.sizeMiB >= svc.persistMiB
    ) "${id} is below the service minimum"
    && require (
      (data != null) == (svc.dataMiB != null) && (data == null || data.sizeMiB >= svc.dataMiB)
    ) "${id} has incompatible data storage"
    && require (
      data == null || data.backup || (svc.allowUnprotectedData or false)
    ) "${id} requires data backup"
    && require (
      unique windows && (windows != [ ] || g.upgrade == "manual")
    ) "${id} needs unique windows and scheduled backups for automatic upgrades"
    && require (
      retention != { }
      && lib.all (
        key:
        builtins.elem key [
          "last"
          "daily"
          "weekly"
          "monthly"
          "yearly"
        ]
      ) (builtins.attrNames retention)
    ) "${id} needs a supported, nonempty retention policy";
  assigned = id: lib.filterAttrs (_: g: g.host == id) guests;
  fits =
    id: h:
    let
      children = builtins.attrValues (assigned id);
      sum = f: lib.foldl' (total: g: total + f g) 0 children;
      used =
        pool: g:
        (if pool == "fast" then g.rootMiB else 0)
        + lib.foldl' (total: v: total + (if v != null && v.pool == pool then v.sizeMiB else 0)) 0 [
          g.volumes.persist
          g.volumes.data
        ];
    in
    h.system != "incus"
    || (
      require (
        sum (g: g.cpu) <= h.budget.cpu && sum (g: g.memoryMiB) <= h.budget.memoryMiB
      ) "${id} exceeds its project CPU or memory budget"
      &&
        lib.all
          (pool: require (sum (used pool) <= h.budget.diskMiB.${pool}) "${id} exceeds its ${pool} budget")
          [
            "fast"
            "bulk"
          ]
    );
  ids = builtins.attrNames hosts ++ builtins.attrNames guests;
  names = lib.mapAttrsToList (_: h: h.hostname) hosts ++ lib.mapAttrsToList (_: g: g.name) guests;
  valid =
    require (unique ids && lib.all name.check ids) "invalid or overlapping deployment IDs"
    && require (unique names) "duplicate hostname or instance name"
    && lib.all lib.id (lib.mapAttrsToList hostValid hosts)
    && lib.all lib.id (lib.mapAttrsToList guestValid guests)
    && lib.all lib.id (lib.mapAttrsToList fits hosts);
  compile =
    id: h:
    let
      identity = {
        inherit schema project id;
        inherit (h) system;
      };
      children = assigned id;
    in
    {
      install = identity // h.install;
      runtime = identity // {
        inherit (h)
          hostname
          budget
          backupConnections
          upgrade
          ;
        guests = children;
      };
      # Public inputs for future provisioning, never a grant of authority.
      provisioning = identity // {
        guests = lib.mapAttrs (_: g: {
          inherit (g) service;
          protected = [ "persist" ] ++ lib.optional (g.volumes.data != null && g.volumes.data.backup) "data";
        }) children;
      };
    };
in
builtins.deepSeq inventory (
  assert valid;
  lib.mapAttrs compile hosts
)
