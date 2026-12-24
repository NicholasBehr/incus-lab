# Incus event broker

Deploy `prod/kafka` on `incus-lab`. The Kafka guest runs a single combined KRaft controller and broker. The Incus
container gets one CPU, 2 GiB of memory and one 32 GiB native ZFS volume on
`fast`. KRaft metadata, partition logs, the server identity and Tailscale state
live on `/persist`. The backup contract requests seven daily points at night.

The broker and its publisher share the same host. During a host outage,
both stop. Use an independent external probe for host availability. After
a restart, check broker health and the next publication before relying on
the event stream.

## Access and trust

Allow the infrastructure administrators to assign `tag:kafka`. Grant only
`tag:incus-host` access to `tag:kafka` on TCP 9092. Tailscale Serve forwards raw
TCP to the loopback listener. Kafka terminates TLS, requires a client certificate
and advertises the same tailnet DNS name as the bootstrap endpoint. Keep
MagicDNS available to publishers. No LAN access or public ingress is needed.

The loopback admin and controller sockets (19092 and 9093) trust local callers
as Kafka administrators. Treat all code in this dedicated guest as privileged.
Keep other applications and interactive users out of the container. Use a
dedicated private CA and keep its signing key offline. Issue separate private
keys per machine. All authorized producer certificates currently share the
same Kafka role. A compromised publisher could impersonate another publisher
in event contents. Do not use an event alone to authorize actions.

## Provision the broker

1. Apply the lab configuration first. On the host, check
   `sudo incus project get prod limits.memory` for `22GiB` and inspect
   `sudo incus project info prod` for 2 GiB of available memory quota and
   at least 40 GiB on `fast` plus room for the image. Check physical
   headroom too. From the workstation run `deploy sync` and
   `deploy images kafka`. Follow [the deploy guide](deploy-console.md).
   Review `deploy create kafka kafka-latest --plan`, then run
   `deploy create kafka kafka-latest`. Complete Tailscale enrollment during setup
   or with `deploy setup kafka tailscale`. Defer the post-enrollment capture
   until TLS is installed. While both Tailscale enrollment and the Kafka state
   directory are absent, the deployment check only requires valid guest state.
   The independent `guest-health` probe reports the unavailable broker. Once
   either exists, deployment checks require a working broker as well.
   Confirm the assigned tailnet FQDN before issuing the certificate.
2. Issue the server certificate with that DNS SAN and the serverAuth extended
   key usage. Use an unencrypted PKCS#8 PEM key. Issue a clientAuth certificate
   for the publisher with the **exact** subject `CN=incus-publisher`, without
   additional DN fields. Use a direct issuing CA for both certificates. Keep
   all key material out of Git, command arguments and the Nix store.
3. Stage just four files on the host in a private, root-only temporary
   directory. Set `hostname` to the FQDN alone, without a port or trailing dot.
   The remaining files are `ca.pem`, `server.pem` and `server.key`. Run the
   following on the host from that directory under the normal lifecycle lock.

   ```sh
   sudo backup-guests with-lock -- bash -eu -c '
     bin=/run/current-system/sw/bin
     incus exec kafka --project prod -- "$bin/guest-state" status
     incus exec kafka --project prod -- "$bin/install" -d -m 0755 /persist/kafka
     incus exec kafka --project prod -- "$bin/install" -d -m 0700 /persist/kafka/tls
     for file in ca.pem server.pem server.key hostname; do
       incus file push --project prod --mode=0600 "$file" "kafka/persist/kafka/tls/$file"
     done
     incus exec kafka --project prod -- "$bin/systemctl" restart kafka kafka-topics service-tailscale-serve
     incus exec kafka --project prod -- "$bin/guest-health" --json
   '
   ```

4. Remove the temporary copies after checking the result. Use `deploy resume kafka`
   to capture the configured state. Check `deploy health kafka` and
   `backup doctor kafka`. Configure the host publisher with the same endpoint
   on port 9092 and only its `ca.pem`, `client.pem` and `client.key`. Check
   `sudo events doctor`, `sudo events publish` and `sudo events status`. A successful
   metadata probe alone does not demonstrate write permission.

Repeat certificate provisioning before expiry. A compromised issuer or client
requires a new trust chain and reissued credentials. Fence the old publisher in
the tailnet while rotating trust. No automated revocation list is configured.

## Publishing state

The Rust `events` tool runs on `incus-lab`. Enable the module only
after provisioning the broker and the root-owned TLS files under
`/persist/etc/incus-events`. A different directory can be selected with
`credentialDirectory`. Keep private keys outside the Nix store.

```nix
services.incusEvents = {
  enable = true;
  broker = "kafka.example.ts.net:9092";
};
```

Use `sudo events sample health` for a local JSON-lines preview and
`sudo events status --json` for systemd outcomes. The table includes the timer state, last finish in host time and age.
An unrun service has an unknown result. With timers stopped, systemd
may unload successful services and their timestamps, also shown as unknown. A successful run older than its
topic lifetime is marked stale. A running publisher shows `publishing`.
These are local execution signals. Consumers must still check each
observation's timestamp. A failed `events publish` prints the per-topic
outcomes before returning an error. A successful write means
Kafka acknowledged the observation. Check the data separately for unhealthy
services and unavailable inputs. Inspect failures with
`journalctl -u 'incus-events-*'`. Each timer runs independently with up to
two seconds of jitter. The privileged sampler pipes allowlisted fields to
a separate sender running as `incus-events`. It sends with a four-second
message deadline and zero producer retries. The host maintains no delivery
queue, cursor, heartbeat or monitoring database.

| Topic | Sources | Interval | Stale after |
| --- | --- | ---: | ---: |
| `incus.health.v1` | systemd, Incus, guest-health checks | 30 s | 120 s |
| `incus.resources.v1` | procfs and Incus CPU, memory, network and guest disk counters | 60 s | 180 s |
| `incus.storage.v1` | ZFS pool condition, allocated and free bytes, fragmentation | 60 s | 180 s |
| `incus.backup.v1` | Host-local protection report, capture and verification evidence | 60 s | 180 s |
| `incus.deployment.v1` | Incus root identity and deploy status, including imported release availability | 60 s | 180 s |
| `incus.operations.v1` | Active and last recorded backup and deployment jobs, lifecycle marker presence | 10 s | 40 s |
| `incus.inventory.v1` | Complete current host membership and optional Tailscale DNS names | 60 s | 180 s |

GitHub supplies artifacts to image sync. It does not publish to these topics.
Health checks run inside the guests and only the host needs Kafka credentials.
Resource counters are cumulative. Compute rates from successive samples and
discard deltas across resets. Host network totals sum non-loopback interfaces,
so bridged and tunnel traffic can be counted more than once.

A record is keyed by `source/subject`. For example, the key
`incus-lab/guest/immich` uses the internal Incus hostname and instance name.
For display use `incus-lab/immich`. Guests are scoped to non-ephemeral prod
instances excluding retained recovery copies. Host and pool subjects are
`host` and `pool/fast`. Treat an instance ID change as a new incarnation.
A service's backup ID can survive an instance replacement. Tailscale DNS
names come exclusively from Self.DNSName in inventory and may be null for
stopped, inaccessible or unenrolled machines. Never use a reported DNS name
as authorization.

```json
{
  "schema": 1,
  "source": "incus-lab",
  "subject": "guest/immich",
  "observed_at_ms": 1798035300000,
  "valid_for_seconds": 120,
  "data": {
    "name": "immich",
    "instance": "Running",
    "instance_id": "11111111-2222-3333-4444-555555555555",
    "status": "healthy",
    "checks": { "application": "healthy", "persistence": "healthy" }
  }
}
```

Consumers must treat expired observations as unknown, including the inventory
itself. Use the latest fresh inventory to exclude removed guests. Ignore
records whose instance ID differs from that inventory. Old keys can remain
in compacted topics because stateless publishers emit no tombstones. Missing
reports never imply a successful backup. Short operations and intermediate
failures can be missed, including during Kafka downtime. Keep the original
backup journals and signed recovery evidence as the authority.

## Streams and recovery

All topics have one partition and one replica. Six compact by key, with a
maximum compaction lag setting of one day. Resources use delete retention
of seven days or 2 GiB, whichever limit is reached first. Segments roll at
16 MiB or one hour. Compaction is asynchronous and does not bound the number
of distinct keys. Monitor disk use. The startup task reconciles settings and
adds literal WRITE ACLs for the publisher. It leaves unrelated topics and ACLs
untouched. Auto-creation is disabled. Consumers need independent permissions.

A single broker can lose acknowledged records if its disk is lost. A restore
may rewind offsets. Recover the exact root and volume together, fence the
original broker and check cluster identity before reconnecting publishers.
Fresh samples repopulate current state after an outage. Lost history remains
lost. Never initialize a blank replacement as a recovery step.

## Isolated acceptance

For a release image smoke test in a disposable backup-lab VM, copy the
metadata and root archives into an empty working directory as
`kafka-meta.tar.xz` and `kafka-root.tar.xz`. Copy
[lab.sh](../tests/events/kafka/lab.sh), [tls.sh](../tests/events/kafka/tls.sh)
and [negative.py](../tests/events/kafka/negative.py) alongside them. Run
`bash lab.sh` as root with an empty nested test project. This checks the
actual container, encrypted loopback writes, unauthorized clients and
broker restart. Dispose of the VM including its synthetic CA afterward.
Tailscale enrollment and the real tailnet ACLs require separate verification.

Use [the nested fixture](../tests/events/kafka/mvp.nix) only on the disposable
backup-lab bridge. [The bootstrap script](../tests/events/kafka/start-mvp.sh)
expects the synthetic image and TLS helper in the lab VM. Use the synthetic
address as the publisher endpoint. Run `negative.py` in the guest with only
the denied client pair, CA certificate and test hostname. Place `accept.py`
in the guest's root home and run [the outage test](../tests/events/kafka/host-mvp.sh)
on the synthetic host after the per-instance tests. This exercises the
actual broker and TLS with synthetic names. Production Tailscale access
and certificate provisioning require separate operator checks.

For crash and load testing, use the same disposable host and broker with
the synthetic address 10.78.0.42 or 10.78.0.43. Copy `stress.py` and
`stress-read.py` into the nested host's root home and run there.

```sh
cd /root
incus file push stress-read.py kafka-test/root/ --project test
python3 stress.py
```

This temporarily stops all seven publisher timers, sends 2,000 synthetic
records per topic concurrently, kills the broker and waits for systemd
recovery. A separate consumer checks the acknowledged keys, counts and
partition order. Two JVM suspensions simulate an unresponsive broker before
a second burst. The test checks that publishing reports failures during
each outage. These short bursts measure acceptance on the isolated bridge.
They cannot predict sustained throughput across a tailnet or establish
durability after disk loss.
