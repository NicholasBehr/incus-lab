# Incus event broker

Deploy `prod/kafka` on `incus-lab`. The Kafka guest runs a single combined KRaft controller and broker. The Incus
container gets one CPU, 2 GiB of memory and one 32 GiB native ZFS volume on
`fast`. KRaft metadata, partition logs, the server identity and Tailscale state
live on `/persist`. The backup contract requests seven daily points at night.

In the lab the broker and its publisher share the same host. During a host outage,
both stop. Use an independent external probe for host availability. After
a restart, check broker health and the next publication before relying on
the event stream.

## Access and trust

Allow administrators to assign `tag:kafka`. Enable MagicDNS and HTTPS
certificates for the tailnet. Certificate names appear in public certificate
transparency logs. Apply the [role grants](#one-broker-for-multiple-hosts) for TCP 9092 and 9094. Keep LAN access and Funnel disabled.

Clients bootstrap with the broker's full MagicDNS name on 9092, using
`SASL_SSL`, SCRAM-SHA-512, the public CA bundle and hostname verification.
[Tailscale Serve](https://tailscale.com/docs/reference/tailscale-cli/serve)
terminates TLS and manages its renewal. Kafka receives SASL traffic on
127.0.0.1:19093. Internal administration and KRaft on 127.0.0.1 ports
19092 and 9093 trust local callers as administrators. Restrict this guest
to broker code. Never forward the internal listeners or expose them on a
bridge. The host verifies topic leaders over the client route before
activating credentials. Offline checks use the local admin connection.

## Provision the broker

Kafka 5.0.1 moves broker administration and enrollment to the Rust
`kafka-admin` and `kafka-enrollment` binaries. Use the existing
`enroll-service` and `deploy setup` commands. A healthy 5.0.0 installation
keeps its KRaft data, policies and credentials without re-enrollment.

Kafka 5.0.0 changed enrollment for both writers. Deploy the updated host
and workstation together. Add `tag:kafka-publisher` alongside
`tag:incus-host` only on trusted producers. Keep the existing host tag.
For 2.x through 4.x installations review `deploy upgrade kafka 5.0.1 --plan`
and upgrade explicitly. Retain the previous root and its paired recovery
point. Older validators can reject new per-host principals. Preserve newer
writes before any paired restore. Existing host slots stay valid. GitHub
notifications pause until the new broker, grants and workflow are in place.
Scheduled reconciliation remains active.

Check the machine pin with
`deploy host doctor`. Use `deploy host setup REV` for initial pinning after
comparing the independent console machine ID.

* **Existing Tailscale-only 1.1.0 guest** – use `deploy sync`, then review
  `deploy upgrade kafka 5.0.1 --plan`. The new authentication protocol
  requires an explicit major upgrade. Run `deploy upgrade kafka 5.0.1`
  and check `deploy health kafka` before `deploy setup kafka`. Keep the
  original guest, persistence, Tailscale identity and backup enrollment.
  The new guest initializes KRaft only on first startup with no Kafka
  directory or initialization marker. An incomplete existing installation
  requires inspection. If both the candidate and original fail health,
  follow lifecycle reconciliation before clearing any marker.
* **Existing mTLS clients** – coordinate downtime and migrate clients.
  The new guest retains populated KRaft data and retires the old managed
  producer grants. It cannot serve old client certificates. Inspect any
  unexpected ACLs or host credential files separately. Preserve the old
  root and paired data for recovery.
* **New installation** – allow 2 GiB RAM and 40 GiB on fast plus image and
  backup headroom. Review `deploy create kafka kafka-latest --plan`, create
  using the reviewed fingerprint and accept setup. Complete Tailscale
  approval when prompted. If interrupted, run `deploy setup kafka`.

On the workstation, `deploy setup kafka` offers the guest's declared
credentials in order. Approve Tailscale first, then `broker`, then the brief
backup interruption. The host verifies the guest identity under the
lifecycle lock. The guest verifies its own online tag and DNS name before
advertising the listener. To complete this from the Kafka guest's root
console after Tailscale enrollment, run `enroll-service enroll broker`,
check `enroll-service status broker` and use `deploy resume kafka` from
the workstation to capture the configured state.

On **each publishing host**, run `sudo enroll-service enroll kafka` in
the host shell and check `sudo enroll-service status kafka`. This is
independent of broker placement and needs no Incus access to the broker.
Each publisher discovers the single tagged broker. The broker generates a
256-bit password and sends it to the authorized peer over Tailscale. Kafka stores
the SCRAM verifier in KRaft. Only the host retains the password in the
root-only directory `/persist/etc/incus-events`. The normal backup escrow
protects Kafka persistence. The publisher password can be replaced without
the workstation storing a copy.

The original incus-lab node alternates between `incus-lab-a` and `incus-lab-b` with literal
WRITE permissions on the seven observation topics and READ on release
hints. Other publisher accounts use `publish-ID-a` and `publish-ID-b`
with the same stable ID hash as readers. Revoke both old slots when
retiring a node or changing its identity. After a successful probe the host
switches its credential directory atomically. The broker removes the prior
grants and overwrites the retired password with a discarded random value.
A failed probe leaves the
previous host credential installed and removes the candidate. Inspect
interrupted changes before retrying. A daily timer
rotates passwords at 90 days. Use `sudo enroll-service enroll kafka` on the publisher to force rotation,
including after restoring an older broker or replacing the host. Rotation
does not require a new TLS certificate. Previously authenticated sessions
may persist until disconnected. Removal of the old ACL cuts off writes.

Check `deploy health kafka`, `backup doctor kafka` and on the host
`sudo events doctor`, `sudo events publish`, `sudo events status` and
`systemctl list-timers 'incus-events*'`. Doctor checks metadata. Publishing
checks actual write acknowledgements. During recovery verify the expected
tailnet name and new credentials before trusting fresh observations.

## Manage topic permissions

Run `deploy setup kafka --policy` on an authorized workstation. The CLI
discovers the single broker by its Tailscale tag. It connects directly on
TCP 9094 without an Incus host profile, administrative SSH or a Kafka
password. Use an untagged administrator workstation. Grant the
[application capability](https://tailscale.com/docs/reference/syntax/grants)
to a tightly restricted group. Any process on an authorized workstation
can edit these policies.

Choose a principal by number. Review the current permissions, then enter
`r`, `w`, `rw` or `-` at each prompt. Enter keeps the current permission.
Only choices within the role appear. Confirm the final map after review.
An empty map disables enrollment and retires both slots. Re-enabling a
disabled identity requires a fresh client setup.

| Identity | Initial access | Permitted choices |
| --- | --- | --- |
| Host | Write seven Incus topics, read release hints | Each Incus topic can be read, written, both or disabled. Release hints are read-only or disabled. |
| T3 | Read eight topics | Read or disable each topic |
| GitHub | Write release hints | Write or disable release hints |

The broker lists the two reserved identities and previously enrolled
node identities. Match the username in the client's credential directory
without the final slot suffix. The role preset applies on first use.
Only assign a tag to a node trusted for that entire preset. Revising a
policy does not delete previously downloaded observations. A new node
identity gets a separate policy. Remove the role tag when retiring a node.

The broker checks the administrator capability on each request, rejects a
changed baseline and updates literal Kafka ACLs for the active slots.
It stores policy in `/persist/kafka-access/policies.json`. After a change
run `sudo enroll-service enroll kafka` on each affected reader or publisher. The returned topic selection
controls the client probes and work until the next renewal. Existing
clients may report delivery failures until refreshed. A denied topic stays
denied at the broker even if the client has a previous selection.
After an interrupted update inspect `kafka-enrollment.service`, the policy
file and the actual ACLs. Health checks reject inconsistent grants. Keep
the matching root and data together for recovery.

## T3 observation access

Kafka 4.0.0 introduced per-node reader slots. Review the broker upgrade
before using [observer enrollment](t3code.md#read-only-production-observations).
Earlier brokers reject persisted reader credentials even after revocation.
Keep the previous paired recovery point and preserve newer writes before
an explicit restore. New topics receive no observer grants by default.

## GitHub release notifications

Kafka 3.0.0 adds a single-partition `github.releases.v1` topic. It retains
one week or 64 MiB of notifications, whichever limit is reached first,
with 8 MiB segments and a 16 KiB message limit. Kafka enforces retention
asynchronously. The host slots can read this topic and write the seven
observation topics. The GitHub slots can only write release notifications.
All grants are literal and topic-specific. There is no consumer group grant.

The workflow publishes a hint after successful main push CI. It cannot
select a download URL or authorize an upgrade. The host checks GitHub
independently on every reconciliation. Keep scheduled reconciliation
enabled even if GitHub notifications appear reliable.

1. Complete Kafka 5.0.1 enrollment and verify host publication.
2. Create the GitHub environment `release-publisher` on
   `NicholasBehr/incus-lab`. Configure **Selected branches and tags** with
   exactly one branch rule named `main`. Avoid tag rules and wildcards.
   Protect changes to the default branch and workflow files.
3. Configure a [Tailscale federated workload identity](https://github.com/tailscale/github-action#workload-identity-federation)
   restricted to this repository and environment. Grant writable auth keys
   only for `tag:github-release`. Allow this tag to reach `tag:kafka` on
   TCP 9092 and 9094. Keep it out of all other grants. Configure environment
   variables `TS_CLIENT_ID` and `TS_AUDIENCE`.
4. Set the repository variable `RELEASE_NOTIFICATIONS` to `true`.
   Check the next **Notify release** run and host journals for
   `incus-release-listener.service` and `guest-image-sync.service`.
   Once migrated, remove the obsolete environment secret `KAFKA_CREDENTIAL`
   and variable `KAFKA_BOOTSTRAP_SERVERS`. No GitHub secret write or
   workstation command is part of the new enrollment.

The release producer discovers the same broker as a persistent client.
It sends `G` over the enrollment connection and holds the connection
through Kafka acknowledgement. The broker serializes issuance for the
single release slot. Completion, disconnect or a 50 second wait for the
response triggers revocation. The enrollment service also retires both
legacy GitHub grants at startup before accepting requests. On interruption,
check `kafka-enrollment.service` and inspect the grants. A stalled or
stopped issuer can delay retirement. SCRAM has no built-in expiry and
revocation does not disconnect already authenticated sessions. Kafka
requires reauthentication within five minutes. Keep the runner ephemeral
and restrict tag assignment to the trusted workflow.

## Publishing state

The host enables managed publication after setup. For a separately managed
endpoint configure `services.incusEvents.broker` and provide root-only
`username` and `password` files. For message shapes see the
[versioned JSON schemas](../packages/event-publisher/schemas/README.md)
and `events schema health`. Collectors and senders validate the contract.
Consumers must also validate Kafka values. The broker enforces permissions
and does not parse the payload.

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
records whose instance ID differs from that inventory. On health, backup and deployment topics a Kafka null value
is a removal tombstone. Handle it before JSON decoding. The publisher
tracks acknowledged guest keys locally. Losing that cache can leave older
keys, so always reconcile with fresh inventory. Missing
reports never imply a successful backup. Short operations and intermediate
failures can be missed, including during Kafka downtime. Keep the original
backup journals and signed recovery evidence as the authority.

## Streams and recovery

All topics have one partition and one replica. Six observation topics compact by key, with a
maximum compaction lag setting of one day. Resources use delete retention
of seven days or 2 GiB, whichever limit is reached first. Segments roll at
16 MiB or one hour. Compaction is asynchronous and does not bound the number
of distinct keys. Monitor disk use. The startup task reconciles settings and
checks literal WRITE ACLs for the publisher. Unexpected ACLs or SCRAM
users require inspection. Auto-creation is disabled. Consumers need independent permissions.

A single broker can lose acknowledged records if its disk is lost. A restore
may rewind offsets. Recover the exact root and volume together, fence the
original broker and check cluster identity before reconnecting publishers.
Fresh samples repopulate current state after an outage. Lost history remains
lost. Never initialize a blank replacement as a recovery step.

## Isolated acceptance

For a release image smoke test in a disposable backup-lab VM, copy the
metadata and root archives into an empty working directory as
`kafka-meta.tar.xz` and `kafka-root.tar.xz`. Copy
[lab.sh](../tests/events/kafka/lab.sh)
and [negative.py](../tests/events/kafka/negative.py) alongside them. Run
`bash lab.sh` as root with an empty nested test project. This checks the
actual container, SCRAM authentication over loopback, write-only ACLs,
broker restart and revocation. The Python test client runs in the disposable
host with only its network namespace switched to the guest's loopback. Dispose of the VM afterward.
Tailscale enrollment and the real tailnet ACLs require separate verification.

Use [the nested fixture](../tests/events/kafka/mvp.nix) only on the disposable
backup-lab bridge. [The bootstrap script](../tests/events/kafka/start-mvp.sh)
expects the synthetic image and [TLS helper](../tests/events/kafka/tls.sh) in
the lab VM. Use the synthetic address as the publisher endpoint. Place `accept.py`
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

### One broker for multiple hosts

Keep one enrolled broker with a unique MagicDNS machine name. Merge
these entries into the existing tailnet policy, preserving the administrator
SSH checks, restricted Incus API access and separate GitHub publisher rule.
Keep the tag owners limited to trusted administrators.

```json
{
  "tagOwners": {
    "tag:kafka": ["group:infra-admins"],
    "tag:kafka-reader": ["group:infra-admins"],
    "tag:kafka-publisher": ["group:infra-admins"]
  },
  "grants": [
    {"src": ["group:infra-admins"], "dst": ["tag:kafka"], "ip": ["tcp:9094"],
     "app": {"incus-lab.net/kafka-policy": [{"edit": true}]}},
    {"src": ["tag:kafka-publisher"], "dst": ["tag:kafka"], "ip": ["tcp:9092", "tcp:9094"]},
    {"src": ["tag:github-release"], "dst": ["tag:kafka"], "ip": ["tcp:9092", "tcp:9094"]},
    {"src": ["tag:kafka-reader"], "dst": ["tag:kafka"], "ip": ["tcp:9092", "tcp:9094"]}
  ],
  "tests": [
    {"src": "tag:kafka-reader", "proto": "tcp", "accept": ["tag:kafka:9092", "tag:kafka:9094"],
     "deny": ["tag:kafka:22", "tag:kafka:9093", "tag:kafka:19092", "tag:kafka:19093", "tag:incus-host:22"]},
    {"src": "tag:kafka-publisher", "proto": "tcp", "accept": ["tag:kafka:9092", "tag:kafka:9094"]},
    {"src": "tag:github-release", "proto": "tcp", "accept": ["tag:kafka:9092", "tag:kafka:9094"],
     "deny": ["tag:kafka:22", "tag:kafka:19092", "tag:incus-host:22"]},
    {"src": "tag:paperless", "proto": "tcp", "deny": ["tag:kafka:9092", "tag:kafka:9094"]}
  ]
}
```

[Grants](https://tailscale.com/docs/reference/syntax/grants) are additive.
Review broader rules if a deny test fails. Keep tag assignment restricted
to administrators. Manually add `tag:kafka-reader` alongside the existing
service tag only on nodes trusted with all eight topics. Keep the original
tag when editing tags or reauthenticating the service. Any process with
network access on a reader node can request its read credential. Treat the
whole node as the trust boundary. Assign exactly one of the three Kafka client roles to each node.
A missing or conflicting role denies enrollment. Keep the GitHub tag
owner and workload identity configured separately. Replace previous
Kafka grants for the general host tag once the dedicated tag is working.

Each client selects exactly one visible `tag:kafka` peer, requires it online
and uses its Tailscale IPv4 for enrollment. Never choose the first of two
brokers. [MagicDNS](https://tailscale.com/docs/features/magicdns) supplies
the full TLS name for Kafka. Keep production commands behind checked admin
SSH. No Incus API or admin SSH access between the two hosts is needed.

The broker binds TCP 9094 to tailscale0. It uses [tailscale whois](https://tailscale.com/docs/reference/tailscale-cli#whois)
on the actual peer address and port, checks the address and role tag,
and selects the account for that role. Readers and additional hosts use
the stable node ID. The original host and release runner retain the
reserved accounts described above. The enrollment channel
uses Tailscale transport encryption. Kafka on 9092 uses TLS and SCRAM.
A persistent client sends one ASCII byte (`-` for first use or the current slot
`a` or `b`). The broker returns `USERNAME PASSWORD` with an optional space and compact JSON topic map, then a newline. Install
only after probing access. Send `+` to commit or `-` to abort and
require a final `+` after cleanup. Serialize requests per node. Never log
the response. Retry explicit enrollment after an interrupted exchange.

To retire a reader remove the tag and verify no other grant permits
either port. Revoke both slots on the broker through the host lifecycle
lock using `kafka-enroll revoke observe-ID-a` and the equivalent for b.
ID is the first 32 lowercase hex characters of SHA-256 over the stable
node ID without a newline. Inspect the stored username on the reader
before retirement. Retired slots have randomized verifiers. Tag removal
alone does not erase cached data or invalidate a password copied to
another authorized node.

Distinct writers on future hosts need separate credentials. Kafka topic
ACLs cannot bind a writer to an event key prefix. Add a source to the
observer allowlist only for mutually trusted writers. Use separate topics
with distinct write ACLs when hosts must be isolated from one another.
