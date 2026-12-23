#!/usr/bin/env bash
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname) == backup-guests-lab ]]
cd /root
address=$(jq -er '.broker | split(":")[0]' /etc/incus-events.json)
[[ $address =~ ^10\.78\.0\.[0-9]+$ ]]
i() { incus --project test "$@" </dev/null; }
i image import meta.tar.xz rootfs.tar.xz --alias kafka
i storage volume create fast kafka-test-persist size=4GiB
i init kafka kafka-test -d root,size=5GiB -c limits.memory=2GiB -c limits.cpu=2
i config device add kafka-test persist disk pool=fast source=kafka-test-persist path=/persist
i config device override kafka-test eth0 ipv4.address="$address"
i start kafka-test
mkdir certs
(cd certs && PATH="$(dirname "$(find /nix/store -name openssl -type f -path '*/bin/openssl' -print -quit)"):$PATH" bash ../tls.sh "$address")
sleep 8
i exec kafka-test -- bash -lec '
  findmnt -M /persist
  chmod 0755 /persist
  echo test:kafka-test:persist:kafka-test-persist >/persist/.incus-service-volume
  install -d -m 700 /persist/kafka/tls
'
i file push certs/{ca.pem,server.pem,server.key,hostname} kafka-test/persist/kafka/tls/
i exec kafka-test -- bash -lec 'systemctl restart incus-guest-persistence kafka kafka-topics; guest-health --json'
