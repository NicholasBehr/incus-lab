# Kafka pilot on incus-cloud

**Operator acceptance pending.** A local VM exercise cannot confirm the
provider's disk controller, boot console, public ingress or tailnet access.
Use a disposable server for installation, repeat installation and outage
drills. Never run the destructive fixture scripts on either production host.

## Prepare the hosts

1. Follow [cloud installation](incus-cloud.md), including a second clean
   installation on a fresh disk before placing any service. Preserve the
   reviewed installer and manifest independently. Confirm that the previous
   machine is fenced and remove its node credentials. Record both boot
   identities privately. Check console recovery, network isolation and the
   fast pool on each installation.
2. [Register the fleet](fleet.md) and complete [host setup](host-lifecycle.md).
   From the workstation check both hosts with `deploy status --json`,
   `deploy -H incus-lab status --details`, `deploy -H incus-cloud status --details`
   and the signed placement inventory. Check Incus service kinds on both
   hosts for a broker under another name. Stop on an unavailable host,
   ambiguous placement or existing Kafka instance. A running broker elsewhere
   requires an explicit handoff plan.
3. Configure the tailnet grants, tag and offline CA in [Kafka provisioning](kafka.md).
   Leave the cloud firewall closed to incoming application traffic. Check
   the full fingerprint and reviewed revision of the synced Kafka image.
   From the workstation run

   ```sh
   deploy -H incus-cloud sync
   deploy -H incus-cloud images kafka
   deploy -H incus-cloud create kafka kafka-latest --plan
   ```

   Confirm the fast-only contract, resource headroom and unused guest name.
   Run the same create command without `--plan` after review. Scope **all**
   workstation deploy and backup commands in the provisioning guide to
   `-H incus-cloud`. Run its host console steps on incus-cloud only. Finish
   TLS and Tailscale enrollment, resume the service, verify the first recovery
   point, escrow placement and verify signed evidence before enabling timers.
   Validate `deploy -H incus-cloud health kafka` and
   `backup -H incus-cloud doctor kafka`. Keep pruning and compaction disabled.
4. In the cloud host terminal record the identical cluster IDs from both
   metadata files in an independent record. Check them again after reboot,
   restart and isolated restore. Never reformat an established cluster.

   ```sh
   sudo incus exec kafka --project prod -- /run/current-system/sw/bin/grep '^cluster.id=' \
     /persist/kafka/kraft/meta.properties /persist/kafka/logs/meta.properties
   ```

## Enable publication one site at a time

Provision the client files in the [publisher directory](kafka.md#publishing-state)
with owner root, directory mode 0700 and file mode 0600. Issue separate client
keys and certificate serials for each host. Keep the required publisher DN.
Check the server DNS SAN and certificate expiry. Keep the CA signing key offline.

First add the publisher module settings from that guide **only to the cloud
host** in a reviewed revision. Configure the exact MagicDNS broker FQDN on
port 9092. After recovery checks, set `lab.incusHost.scheduled = true` in
the cloud definition in place of its disabled setting. Use the guarded
[host update procedure](host-lifecycle.md), including confirmation and
`deploy host doctor incus-cloud`. Verify all seven timers with
`systemctl list-timers 'incus-events-*'` on the host. Keep failed
observations visible in the journal. Repeat publisher enablement on
incus-lab only after the cloud-only check passes. Leave its existing backup
schedule in place.

## Check independent receipt

On incus-cloud in the reviewed checkout, set `cluster` to the recorded ID
and `dns` to the broker FQDN without a trailing dot. Synchronize both clocks.
Keep reports outside the checkout and private. This diagnostic runs the
guest's installed Python on stdin against the privileged loopback listener.
Review the script before running it. It reads the newest 512 offsets per
partition with an aggregate 8 MiB limit, writes no events and commits no
consumer offsets. Use `--cloud-only` only for the first stage on a fresh
broker. For subsequent fleet checks omit it.

```sh
umask 077
since=$(date +%s%3N)
sudo events doctor && sudo events publish && sudo events status
# For the fleet check, publish on incus-lab as well after recording since.
# Alternatively allow 90 seconds for both sets of timers.
sudo incus exec kafka --project prod -- /run/current-system/sw/bin/python3 - \
  --cluster-id "$cluster" --broker-dns "$dns" --since-ms "$since" --cloud-only \
  < tests/kafka-pilot.py > "$HOME/cloud-receipt-$since.json"
```

Require a successful exit and JSON `"pass": true`. The check requires the
dedicated broker's exact seven publisher grants and topic policies. It
checks fresh host, pool and guest records against inventory instance IDs
and requires healthy services. Compare guest counts and membership with
the two host inventories independently. A healthy publishing path cannot
prove service ownership, backup integrity or distinct client keys. The
shared Kafka role allows one compromised publisher to spoof another.
Check the signed backup inventory and actual schedules separately.

## Outage, durability and measurement

- On disposable infrastructure only, save a successful fleet report, isolate
  the broker and confirm publication fails on both hosts. After 180 seconds
  without a sample, all seven observations must be treated as unknown.
  Verify the lab can still serve guests and run local deployment planning
  and backup checks. Use the [isolated outage test](kafka.md#isolated-acceptance)
  to check discarded observations. Kafka cannot report its own outage through
  this path. An independent monitor is still needed.
- Restore connectivity and record a new `since` before republishing. Require
  fresh records from both hosts. Compare the original cluster ID and offset
  ranges. A restored volume can rewind the log. Do not claim uninterrupted
  history or automatic failover.
- Record the start and end UTC times of the measurement interval. Capture
  host `ip -s link show tailscale0` counters at both ends, noting unrelated
  traffic. Measure allocated log bytes in the guest using
  `du -sB1 /persist/kafka/logs` and pool headroom with `zpool list -p fast`
  on the host. Observe a full retention period. Compaction is asynchronous.
  On a separate disposable fast filesystem with matching properties use a
  bounded synchronous write workload and collect fsync p50 and p99. Do not
  benchmark against the live Kafka directory.
- Observe an actual night timer and record shutdown, snapshot, restart and
  guest-ready times from the journal. Verify the matching remote root and
  data with `backup -H incus-cloud history kafka --latest --details` and
  `backup -H incus-cloud doctor kafka`. Record the first complete repository
  check with `backup -H incus-cloud verify kafka` and inspect its job result.
  Restore a paired image and volume **only in an isolated recovery environment**
  with outbound access fenced before boot. Compare the KRaft ID and retained
  data, record observed data loss and time to health, then dispose of the
  isolated copy. Never bring up a second copy of the live tailnet identity.

## Acceptance record

Fill this privately for each provider trial. Preserve receipt JSON and
redacted evidence independently. Any unknown required measurement keeps
the pilot open. A receipt alone cannot authorize rollout or reclamation.

| Evidence | Recorded result |
| --- | --- |
| Operator, UTC interval, region, SKU, revision, installer digest | Pending |
| Firmware, disk identity and bytes, kexec, console rescue, two builds | Pending |
| Ingress denial, DNS and TLS SAN, distinct issuer serials, old writers absent | Pending |
| Host versions, Kafka version and image, placement and KRaft ID | Pending |
| Cloud-only, fleet and post-outage reports with guest counts | Pending |
| Network bytes, disk growth, free space, retention period, fsync p50/p99 | Pending |
| Backup pause, restart time, scheduled recovery point, complete verification | Pending |
| Fenced restore duration, checked offsets and observed data loss | Pending |
| Lab operation during cloud outage, remaining risks and recovery owner | Pending |
| Operator decision and next review date | Pending |
