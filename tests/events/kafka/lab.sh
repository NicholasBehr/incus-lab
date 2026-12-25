#!/usr/bin/env bash
# In a fresh disposable backup-lab VM only. Exercise the real release image
# on loopback, with no Tailscale login, provider access or production secrets.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
[[ -s kafka-meta.tar.xz && -s kafka-root.tar.xz ]]
scripts=$(dirname "$(realpath "$0")")
umask 077
i() { incus --project test "$@" </dev/null; }
guest() { i exec kafka-test -- /run/current-system/sw/bin/bash -lec "$1"; }
[[ $(i list -f json | jq length) == 0 ]]
i image import kafka-meta.tar.xz kafka-root.tar.xz --alias kafka
i storage volume create fast kafka-test-persist size=32GiB
i init kafka kafka-test -d root,size=8GiB -c limits.memory=2GiB -c limits.cpu=1 -c user.service.project=test
i config device add kafka-test persist disk pool=fast source=kafka-test-persist path=/persist
i start kafka-test
sleep 8
guest 'guest-state prepare --initialize'
i restart kafka-test --timeout 120
sleep 8
guest 'systemctl start kafka-topics; kafka-health; install -d -m700 /run/test-client'
i file push "$scripts/negative.py" kafka-test/run/test-client/
guest 'cd /run/test-client; umask 077; python3 -c "import secrets; print(secrets.token_hex(32))" >password; kafka-enroll apply incus-lab-a --loopback <password; python3 negative.py'
guest 'systemctl restart kafka; systemctl start kafka-topics; kafka-health; guest-state status'
guest 'kafka-enroll probe incus-lab-a </run/test-client/password; kafka-enroll revoke incus-lab-a; ! kafka-enroll probe incus-lab-a </run/test-client/password'
