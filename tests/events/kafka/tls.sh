#!/usr/bin/env bash
# Synthetic TLS endpoint in the disposable nested host.
set -euo pipefail
umask 077
[[ $# == 1 && $1 =~ ^10\.78\.0\.[0-9]+$ && -z $(ls -A) ]]
echo "$1" >hostname
echo incus-lab-a >username
openssl rand -hex 32 >password
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=synthetic \
  -addext "subjectAltName=IP:$1" -keyout server.key -out ca.pem
