# Install incus-cloud

This guide covers the installation step of the [cloud plan](incus-cloud-plan.md).
Treat this as a pilot until a disposable Hetzner server has passed the provider
checks below. The lab and cloud are independent hosts. Do not run the installer
on the physical lab, an existing service host or a server holding data.

## Build and approve a release

The manual **Build cloud installer** workflow builds a reviewed main revision
on Linux. The artifact contains a self-contained kexec tar and an unsigned
manifest. The workflow cannot publish a release or sign on your behalf.
Use a separate Ed25519 release signing identity held off-host. Distribute
its public key independently to trusted workstations. Never trust a key
supplied with the downloaded manifest.

For an independent build use a clean Linux checkout and the exact same Git
revision. The generated revision file belongs in the temporary export only.

```sh
set -eu
revision=$(git rev-parse HEAD)
src=$(mktemp -d)
git archive "$revision" | tar -x -C "$src"
printf '%s\n' "$revision" > "$src/cloud-revision"
drv=$(nix path-info --derivation --no-update-lock-file "path:$src#incus-cloud-installer")
out=$(nix-store --realise --option max-jobs 1 --option cores 1 "$drv")
python3 "$src/hosts/incus-cloud/installer/manifest.py" "$revision" "$out/installer.tar" > expected.json
cmp expected.json release/manifest.json
```

Check the downloaded tar against the approved digest and byte count. Investigate
any discrepancy before signing. On a trusted workstation use the public key
of the matching agent identity with OpenSSH. Publish the three files as release
assets named exactly as below on the tag `cloud-REV` at the full reviewed
commit in this repository. Never replace assets under an existing tag.
Preserve a separate offline copy and the pinned public key.

```sh
ssh-keygen -Y sign -n incus-cloud-installer-v1 -f "$SIGNER_PUB" release/manifest.json
ls release/installer.tar release/manifest.json release/manifest.json.sig
deploy host bootstrap incus-cloud --revision "$revision" \
  --release release --signer "$SIGNER_PUB" > cloud-init.yml
```

The workstation needs only the manifest, signature and trusted public key to
render user data. Use the updated workstation package or invoke it with
`nix run path:.#deploy -- host bootstrap ...`. No backup profile is needed.

## Preflight the actual release

Before buying the disposable pilot, verify the public download from a clean
checkout of the signed main commit. Keep the release files and the output
directory outside the checkout. Refresh origin/main and check the required
CI results independently. Use Python 3.11 or later, Git, Nix, OpenSSH and curl.

```sh
git fetch origin main
revision=$(git rev-parse HEAD)
bash hosts/incus-cloud/prepare.sh "$revision" "$HOME/Downloads/release" \
  "$SIGNER_PUB" "$HOME/Downloads/cloud-$revision"
```

The check matches the tar to the local manifest, verifies its signature
using the pinned public key and downloads the entire published tar for
a byte comparison. Only after those checks pass does it write the kit
including `cloud-init.yml`. An existing kit is never reused. Keep the tar
and your independently trusted public key separately. A test build or
an unpublished Git checkout cannot produce an approved kit.

For a first trial look for the x86 CPX22 in Germany on the
[provider sizing page](https://www.hetzner.com/cloud/).
Confirm availability, actual local disk size, price including IPv4 and the
server location in the console. Choose a larger x86 plan if needed. Do not
substitute an Arm server or a smaller root plus an attached Volume.
[Hetzner Cloud Firewalls](https://docs.hetzner.com/cloud/firewalls/faq/)
drop inbound connections when the inbound rule list is empty. Keep outbound
rules empty for the pilot and verify the firewall is attached at creation.

## Fresh machine

1. In the Hetzner Console create one new Debian x86_64 server with at least
   two vCPUs, 4 GB RAM and a writable GPT disk of at least 80,000,000,000
   bytes. Use IPv4 and optionally IPv6. Attach no Volumes. Apply a deny-inbound
   cloud firewall at creation. Permit outbound DNS, HTTPS, package repositories
   and Tailscale. Keep public SSH closed, even during installation. No SSH key
   or secrets go in user data. Paste the generated cloud-init.
2. Keep the provider console available. Debian checks the asset size and hash
   before extraction, then switches to the NixOS RAM installer. The original
   ext4 root UUID is passed to the guard. The wizard accepts only one sda disk
   with that root and optional small BIOS and EFI partitions. Check its serial,
   size, target closure and revision against the intended machine. Enter your
   assigned IPv6 address including /64, or type none for IPv4 only. Use the
   provider address, never an arbitrary address in someone else's prefix.
3. Only on a confirmed disposable machine, type the exact erase phrase on the
   console and enter the new admin password twice. Store it in the operator
   vault. Disko destroys the entire disk, creates a BIOS boot partition, EFI
   partition and ZFS pool, and captures the pristine root. Installation uses
   the bundled closure offline. The plaintext password stays in RAM.
4. After reboot, sign in as admin from the console. Run
   `sudo enroll-service enroll tailscale` and authorize the device. Review the
   tag and grants, including any existing tag:t3 access to tag:incus-host.
   Confirm the actual tailnet destination and logical hostname independently.
   Verify admin SSH, denied root SSH and sudo in a second terminal. Keep the
   console open until all succeed. Do not enroll an additional live machine
   with the same logical identity.
5. Check `sudo zpool status -x`, `sudo incus storage list`,
   `sudo incus project list`, `systemctl --failed` and
   `cat /etc/incus-host.json`. Reboot again and verify the root resets, the
   admin login and machine identity survive, and Incus preseed is idempotent.

This is a single-device pool. Keep space for /nix, generations, imports,
snapshots and restores. Run one Kafka container (1 CPU, 2 GiB RAM, 8 GiB
root and 32 GiB persistence). Production allows 4 GiB RAM and 80 GiB of
logical disk quotas so a stopped, fenced predecessor can coexist with its
replacement during restore. These quotas exceed physical capacity. Before
restoring, verify actual free space covers the incoming data, root and
working space while retaining the old copy. Resize first if necessary.
Keep test guests stopped during recovery. The test project allows 512 MiB
and 4 GiB disk. ZFS ARC is capped at 384 MiB. Only the fast pool is present.
The cloud rejects unsupported release contracts.
Automatic image synchronization stays off until GitHub enrollment.
Manual sync selects Kafka. Backup scheduling, recurring verification, incremental
rotation and event publishing stay off during bootstrap. Do not create real
workloads until workstation trust, enrollment, recovery and timers are ready.
The lab retains its existing policies.

After [fleet setup](fleet.md) follow the [Kafka pilot](kafka-pilot.md).
After verifying signed enrollment and recovery, enable `lab.incusHost.scheduled`
in the cloud configuration in a separate reviewed commit. This enables
rotation, dispatch and monthly verification together. Set
`services.serviceDeployment.sync = true` only after verifying manual sync.
Use [guarded upgrades](host-lifecycle.md) for those commits. Verify actual
timer times with `systemctl list-timers 'backup-guests*'` on each host.

Cloud windows start at 04:45, 10:45, 16:45 and 22:45 Zurich time with up to
an hour of jitter. Verification runs on day two at 06:00. Each cloud job uses
one worker. The lab starts its windows 90 minutes earlier and verifies on
day one. Long jobs and workstation sessions can still overlap. An early
inventory transport failure retries after one and three seconds. Check
provider sessions after repeated failures. Never automatically replay a
write or break a lock on the assumption that a timeout means saturation.

## Failure and acceptance

If the download, signature, UUID, layout, kexec or closure checks fail, stop.
Use the console and inspect cloud-init output. Do not weaken the guard or
retry partitioning on a partly installed system. For a disposable machine,
recreate Debian and repeat with a new reviewed bootstrap. If the disk may
contain state, fence the machine and use provider rescue for read-only
inspection first. Do not force ZFS imports. For a bad generation use the
previous GRUB entry. A generation rollback does not undo data migrations.

The restricted Incus fixture uses `incus-cloud-test-installer`, serial console,
the Incus VM agent and disabled backup integration. Both installers require
at least 3,700,000 KiB of kernel-visible memory to allow for reserved RAM.
Never publish this artifact. Test user data with a synthetic signer and a
local HTTPS mirror. Verify refused corrupt inputs, installation, two boots,
storage and networking. Provider acceptance additionally requires a disposable
Hetzner pilot, real firewall and console checks, firmware and disk mapping,
assigned IPv6 routing, interactive Tailscale and rescue. See the
[implementation gates](incus-cloud-plan.md) before promotion.

## Repeat the local acceptance tests

Run these checks separately on x86_64 Linux. Use the one-job procedure in
the repository instructions when memory is limited.

- Build `checks.x86_64-linux.cloud-host` to compare site invariants, run disk
  and address refusal tests, reject insufficient CPU or memory and simulate
  a truncated, corrupted or unavailable
  download. The Nix sandbox also simulates console cancellation, mismatched
  passwords and an interrupted partitioner followed by a repeat attempt.
- Build `incus-cloud-test-installer` and generate a throwaway manifest with
  the same temporary revision export as above and pass `--test` before the
  revision to `manifest.py`. Production checks reject this artifact. Use a synthetic signing key. Change a byte in
  the signed manifest and require the renderer to fail with empty stdout.
  Restore the original manifest and render again.
- Create a disposable x86_64 Debian VM in the restricted test project with
  a serial console, two vCPUs, 4 GiB RAM, Secure Boot off and one
  80 GB SCSI root disk. Check disk identity before continuing. Validate
  user data using `cloud-init schema`. For offline release testing, serve
  only the test tar from a loopback HTTPS server inside Debian with a
  temporary trusted localhost certificate. Change the download URL in the
  test user data to that mirror. Keep the original byte count and digest.
  Use a fresh NoCloud instance ID and make the mirror start before
  `cloud-final.service`. Reboot and follow the serial console.
- Complete the wizard with synthetic credentials. Verify the installed boot
  uses GRUB without the mirror, only fast exists, the API is loopback-only
  and no public SSH listener exists. Record the machine ID. Put one sentinel
  in the root dataset and one in /persist. Reboot and verify only the latter
  survives and the ID matches. Test an unprivileged container on both address
  families, check the metadata drop counter and require VM and nesting
  requests to fail.
- To exercise Kafka on this disposable VM, record the default test limits
  first. In the nested test project only, mirror the production disk and
  memory ceilings and allow two CPUs for the restore pair. Import the Kafka
  guest with synthetic TLS credentials, check the single CPU and 2 GiB
  cgroup limit, then write and read records on all seven topics. Stop the
  broker before taking a persistence snapshot. Start a fresh container with
  a copy of that snapshot and the matching test volume marker. Verify the
  original cluster ID and every record while the predecessor stays stopped.
- Finally, on a disposable fixture only, rename the pristine root snapshot
  under the lifecycle lock and check that normal boot is blocked.
- Separately boot the seven-disk lab workshop and check both pools, preseed
  and failed units. Repeat the [backup integration tests](backup-testing.md)
  on the nested backup fixture with synthetic repositories for both guest
  types. Remove the test guests and their independent test volumes.
