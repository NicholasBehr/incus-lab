# Service-owned handlers extend the standard CLI after the base command
# validates root, the manifest and the persistence mount.
{ pkgs, lib }:
base: providers:
if providers == { } then
  base
else
  pkgs.writeShellScriptBin "enroll-service" ''
    set -eu
    base=${base}/bin/enroll-service
    if [[ $# == 1 && $1 == list ]]; then
      "$base" list
      printf '%s\n' ${lib.escapeShellArgs (builtins.attrNames providers)}
      exit
    fi
    if [[ $# == 1 && $1 == status ]]; then
      "$base" status
      ${lib.concatStringsSep "\n" (
        lib.mapAttrsToList (_: p: lib.optionalString p.required "${p.binary} status") providers
      )}
      exit
    fi
    if [[ $# == 2 && ( $1 == status || $1 == enroll ) ]]; then
      case "$2" in
        ${lib.concatStringsSep "\n" (
          lib.mapAttrsToList (key: p: ''
            ${lib.escapeShellArg key})
              "$base" list >/dev/null
              if [[ $1 == enroll && ! -t 0 ]]; then
                echo "Enrollment requires an operator terminal" >&2
                exit 1
              fi
              exec ${p.binary} "$1"
              ;;
          '') providers
        )}
      esac
    fi
    exec "$base" "$@"
  ''
