# Manage two independent hosts

Install the same reviewed workstation release of `backup` and `deploy`.
Update each host to a generation containing the fleet gateway before adding
it. The first update from a pre-fleet generation follows the
[manual boot procedure](host-operations.md). Run the
[cloud installer](incus-cloud.md) only on a fresh machine.

## Select a target

Without a fleet file, both commands keep the existing default profile and
output. The workstation also accepts `--profile FILE` for an independent
single-host session. This explicit path uses that profile's trust checks
and does not consult the fleet machine pins. Keep it for bootstrap and
recovery. Commands on a host always operate locally.

Create a separate profile per host with `backup init FILE`. Record each
machine ID with `cat /etc/machine-id` at its independent console. Follow
[the inventory format and signing procedure](backup-admin.md#fleet-profile-and-placement-escrow).
Check both names and the authenticated admin destination before signing.

```sh
deploy hosts
deploy hosts escrow
deploy status
backup jobs --json
deploy -H lab images
deploy --host cloud create kafka --plan
backup -H lab run --plan
deploy -H lab upgrade --all --plan
backup -H lab follow 997b27
```

Use one host selector before the command. Fleet-wide status, jobs, images,
backup history, health and doctor queries run in stable host order for
display. The CLI checks identities sequentially so interactive Tailscale
checks remain readable, runs up to four unattended requests concurrently,
and retries sudo prompts one at a time on a terminal. Allow 180 seconds for
identity or interactive authentication per host and 120 seconds per
unattended request. JSON mode returns a versioned object with a `hosts`
map. Each entry has `ok` and data or an error. A partial result exits
unsuccessfully. Selecting one host retains the original command output.

For a service command without a selector, record its expected canonical
host in `placements` and escrow the change. The CLI checks that every host
answered and exactly one matching service exists at the recorded location.
Always scope creation, host-wide changes, maintenance inventory, recovery
and job IDs. When multiple hosts deliberately use the same service name,
specify the host. A failed request never falls through to the other host.

A placement records an operator decision. Editing it does not move any
data or change a running service. Review and re-sign it after provisioning,
retirement or host replacement. Keep the independent digest and signing key
for clean import. Never share guest identities between sites.

For operating system changes see [guarded host updates](host-lifecycle.md).

## Disposable verification

Use two independent test VMs following the synthetic host procedure in
[backup testing](backup-testing.md). Build each variant separately. For
example, from the repository root on Linux run

```sh
drv=$(nix eval --impure --raw --expr "(import ./tests/fleet-host.nix {
  backupLab = (builtins.getFlake \"path:$PWD\").nixosConfigurations.backup-lab;
  variant = \"east\";
}).drvPath")
nix-store --realise --option max-jobs 1 --option cores 1 "$drv"
```

Boot east and west separately, then run `bash tests/fleet-prep.sh` inside
each empty fixture. The synthetic blank snapshot and bind mounts exercise
the health checks. They do not simulate physical disk failure. On west,
place the Kafka and Immich deployment contracts as `kafka.nix` and
`immich.nix` alongside the Debian metadata and container image before
running `bash tests/fleet-placement.sh`.

On east, register trial and boot as system generations and reselect east
before running `bash tests/fleet-activation.sh`. The script leaves a staged
boot for explicit reboot and confirmation from a fresh session. After
confirming boot, use the isolated variant to test loss of SSH without
confirmation and the failed variant to test an activation error. Inspect
the lifecycle marker and selected generation after each fault. The rescue
variant deliberately boots to emergency mode. Use only with independent
console access and a known previous boot entry.

See [offline migration](offline-migration.md) for the read-only cross-host preflight.
