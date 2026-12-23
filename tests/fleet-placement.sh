#!/usr/bin/env bash
# Inside fleet-west only, with synthetic checkout and disposable Debian image.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == fleet-west ]]
[[ ! -e /etc/deploy-guest.json && ! -e /var/tmp/fleet-source ]]
mkdir -p /var/tmp/fleet-source/guests/{kafka,immich}
cp kafka.nix /var/tmp/fleet-source/guests/kafka/deployment.nix
cp immich.nix /var/tmp/fleet-source/guests/immich/deployment.nix
chown -R nobody /var/tmp/fleet-source
git_guest() {
  runuser -u nobody -- git -C /var/tmp/fleet-source "$@"
}
git_guest init -q
git_guest add guests
git_guest -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm fixture
rev=$(git_guest rev-parse HEAD)
cat >/etc/deploy-guest.json <<'JSON'
{"repository":"fixture/host","checkout":"/var/tmp/fleet-source","fetch_user":"nobody","capabilities":{"pools":["fast"],"profiles":["default"],"nesting":false,"virtualMachines":false,"render":false}}
JSON
if deploy-guest create prod photos immich-latest --plan >photos.log 2>&1; then exit 1; fi
grep 'host lacks Intel render device' photos.log
mkdir fixture
tar xJf incus.tar.xz -C fixture
sed -i '/^expiry_date:/d' fixture/metadata.yaml
tar cJf kafka.tar.xz -C fixture metadata.yaml templates
incus image import kafka.tar.xz rootfs.squashfs --project prod --alias kafka-latest \
  user.service.kind=kafka user.service.repository=fixture/host user.service.revision="$rev"
deploy-guest create prod broker kafka-latest --plan
backup-guests with-lock -- incus project set prod limits.disk.pool.fast=35GiB
if deploy-guest create prod broker kafka-latest --plan >capacity.log 2>&1; then exit 1; fi
grep 'insufficient project quota for disk.fast' capacity.log
[[ $(incus list --project prod -f json | jq length) == 0 ]]
