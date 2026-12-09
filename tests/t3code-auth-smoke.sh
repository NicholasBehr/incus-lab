#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 SESSION_JSON NODE_BINARY active|revoked" >&2
  exit 2
fi

session_json=$1 node=$2 expected=$3
case "$expected" in active|revoked) ;; *) exit 2 ;; esac
headers=$(mktemp)
trap 'rm -f "$headers"' EXIT
chmod 0600 "$headers"

"$node" - "$session_json" "$headers" <<'JS'
const fs = require('node:fs');
const session = JSON.parse(fs.readFileSync(process.argv[2], 'utf8'));
if (!session.token || !session.sessionId) process.exit(1);
fs.writeFileSync(process.argv[3], `Authorization: Bearer ${session.token}\n`, { mode: 0o600 });
JS

curl --fail-with-body --silent --show-error http://127.0.0.1:3773/api/auth/session |
  "$node" -e 'let s="";process.stdin.on("data",c=>s+=c);process.stdin.on("end",()=>{if(JSON.parse(s).authenticated!==false)process.exit(1)})'

curl --fail-with-body --silent --show-error -H "@$headers" http://127.0.0.1:3773/api/auth/session |
  "$node" -e 'let s="";process.stdin.on("data",c=>s+=c);process.stdin.on("end",()=>{if(JSON.parse(s).authenticated!==(process.argv[1]==="active"))process.exit(1)})' "$expected"

echo "synthetic bearer session: $expected; anonymous session: denied"
