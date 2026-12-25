#!/usr/bin/env bash
# Run on an empty disposable nested lab with old/new release archives.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
umask 077
i() { incus --force-local --project test "$@"; }
guest() { i exec migration -- "/run/current-system/sw/bin/$1" "${@:2}"; }
ready() {
  for _ in {1..90}; do
    if guest guest-health --json 2>/dev/null | jq -e '.checks.broker=="healthy" and .checks.persistence=="healthy"' >/dev/null; then
      return 0
    fi
    sleep 2
  done
  guest systemctl status kafka kafka-topics --no-pager
  return 1
}
i image import old-meta.tar.xz old-root.tar.xz --alias old
i image import metadata.tar.xz rootfs.tar.xz --alias new
i init old migration --no-profiles --storage fast -d root,size=5GiB \
  -c limits.cpu=1 -c limits.memory=2GiB -c user.service.project=test -c user.service.kind=kafka
i storage volume create fast migration-persist size=1GiB
i config device add migration persist disk pool=fast source=migration-persist path=/persist
i start migration
for _ in {1..60}; do
  if guest guest-state prepare --initialize; then break; fi
  sleep 1
done
i restart migration --timeout 120
ready
secret=$(openssl rand -hex 32)
printf %s "$secret" | guest kafka-enroll apply incus-lab-a --loopback
pid=$(i list migration --format=json | jq -er '.[] | select(.name=="migration") | .state.pid | select(. > 1)')
printf %s "$secret" | nsenter --net --target "$pid" python3 negative.py
offsets() { guest kafka-get-offsets.sh --bootstrap-server 127.0.0.1:19092 | grep '^incus\.' | sort; }
offsets > before
[[ $(wc -l < before) == 7 ]]
i stop migration --timeout 120
i storage volume snapshot create fast migration-persist before
i rebuild new migration
i start migration
ready
printf %s "$secret" | guest kafka-enroll probe incus-lab-a
offsets | cmp before -
other=$(openssl rand -hex 32)
user=publish-0123456789abcdef0123456789abcdef-a
printf %s "$other" | guest kafka-enroll apply "$user" --loopback
printf %s "$other" | guest kafka-enroll probe "$user"
github=$(openssl rand -hex 32)
printf %s "$github" | guest kafka-enroll apply github-release-a --loopback
printf %s "$github" | guest kafka-enroll probe github-release-a
i stop migration --timeout 120
i storage volume snapshot restore fast migration-persist before
i rebuild old migration
i start migration
ready
printf %s "$secret" | guest kafka-enroll probe incus-lab-a
offsets | cmp before -
echo "PASS populated offline migration, original publisher and paired rollback"
