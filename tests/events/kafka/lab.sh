#!/usr/bin/env bash
# In a fresh disposable backup-lab VM only. Exercise the real release image
# on loopback, with no Tailscale login, provider access or production secrets.
set -euo pipefail
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
[[ -s kafka-meta.tar.xz && -s kafka-root.tar.xz ]]
scripts=$(dirname "$(realpath "$0")")
umask 077
i() { incus --project test "$@" </dev/null; }
guest() { i exec kafka-test -- bash -lec "$1"; }
[[ $(i list -f json | jq length) == 0 ]]
i image import kafka-meta.tar.xz kafka-root.tar.xz --alias kafka
i storage volume create fast kafka-test-persist size=32GiB
i init kafka kafka-test -d root,size=8GiB -c limits.memory=2GiB -c limits.cpu=1 -c user.service.project=test
i config device add kafka-test persist disk pool=fast source=kafka-test-persist path=/persist
i start kafka-test
mkdir broker-fixture
(
  cd broker-fixture
  export PATH
  PATH="$(dirname "$(find /nix/store -name openssl -type f -path '*/bin/openssl' -print -quit)"):$PATH"
  bash "$scripts/tls.sh" localhost
)
sleep 8
guest 'guest-state prepare --initialize; systemctl restart incus-guest-persistence; guest-state status; install -d -m700 /persist/kafka/tls /run/test-client'
i file push broker-fixture/{ca.pem,server.pem,server.key,hostname} kafka-test/persist/kafka/tls/
i file push broker-fixture/{ca.pem,client.pem,client.key,denied.pem,denied.key,hostname} "$scripts/negative.py" kafka-test/run/test-client/
guest 'systemctl restart kafka kafka-topics; kafka-health; cd /run/test-client; python3 negative.py .'
incus --project test exec kafka-test -- bash -lc 'cd /run/test-client && python3 -' <<'PY'
from confluent_kafka import Producer

producer = Producer({
    "bootstrap.servers": "localhost:9092",
    "broker.address.family": "v4",
    "security.protocol": "ssl",
    "ssl.ca.location": "ca.pem",
    "ssl.key.location": "client.key",
    "ssl.certificate.location": "client.pem",
    "message.timeout.ms": 10000,
    "acks": "all",
})
results = []
for topic in "health resources storage backup deployment operations inventory".split():
    producer.produce(f"incus.{topic}.v1", b"{}", key=b"fixture",
                     on_delivery=lambda error, msg: results.append(error))
assert producer.flush(15) == 0 and results == [None] * 7, results
print("All seven topics accepted authenticated writes.")
PY
guest 'systemctl restart kafka; systemctl start kafka-topics; kafka-health; guest-state status'
