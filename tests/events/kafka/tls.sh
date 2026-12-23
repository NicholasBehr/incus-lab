#!/usr/bin/env bash
# Disposable acceptance test only. Never transfer the signing key to the broker.
set -euo pipefail
umask 077
[[ $# == 1 ]]
if [[ $1 == localhost ]]; then
  san=DNS:localhost
elif [[ $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  san=IP:$1
else
  exit 1
fi
[[ -z $(ls -A) ]]
echo "$1" >hostname
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -x509 -days 2 -addext "keyUsage=critical,keyCertSign,cRLSign" -subj /CN=synthetic-root -keyout ca.key -out ca.pem
for name in server client denied; do
  case $name in
    server) cn=kafka-test; printf 'subjectAltName=%s\nextendedKeyUsage=serverAuth\n' "$san" >usage ;;
    client) cn=incus-publisher; echo extendedKeyUsage=clientAuth >usage ;;
    denied) cn=unknown; echo extendedKeyUsage=clientAuth >usage ;;
  esac
  openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$cn" -keyout "$name.key" -out "$name.csr"
  openssl x509 -req -in "$name.csr" -days 2 -CA ca.pem -CAkey ca.key -CAcreateserial -extfile usage -out "$name.pem"
done
