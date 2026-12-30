# Provision a host or guest

This is a proposed contract with a read-only [Rust demonstration](../tests/provisioning/src/main.rs).
For current production procedures use [bare-metal installation](installation.md),
[gateway installation](gateway.md) and [guest creation](deploy-console.md#release-selection-and-creation).
The production Incus host still requires the multi-step install. The workstation
command `nix run path:.#deploy -- create` already guides guest creation and escrow.

See the [local SFTP distribution rehearsal](provisioning-distribution.md) for
signed grants and withdrawals.

## Try the proposed workflow

From a checkout containing this experiment, run the following on a trusted
development machine. The example uses [synthetic declarations](../tests/deployment-contract/fixtures.nix)
and simulated observations. Select an ID to see its next action.

```sh
nix run path:.#provision-demo
```

Pass `-- physical` for the new host, `-- archive` for a guest on an enrolled
host or `-- --walkthrough` to follow the documents deployment through
enrollment, an interrupted operation, creation, recovery and revocation.
The demo has no production mode. It never partitions disks, issues credentials,
queries 1Password, contacts storage or creates instances.

## Adding a physical host

The proposed operator interface has one entry point per side. These commands
are design targets and do not exist yet.

1. Declare a stable host ID, hostname, system, reviewed disk identifiers,
   capacity and upgrade policy in Git. Publish the reviewed installation plan
   and the host-specific runtime view. A machine with unknown disks can run
   the installer in discovery mode first to export a public hardware report.
2. Boot the verified Incus host ISO from USB or virtual media. The ISO should
   launch the installer automatically. To restart it from the console run
   `host-install`. Select the declared host. The installer compares the plan
   against the actual hardware without writing to disks.
3. Pair the installation from a trusted Apple Silicon Mac or Linux checkout with
   `nix run path:.#admin -- provision`. Select the pending host, compare its
   public key fingerprint and plan digest with the console and approve once.
   Transfer the request and reply by removable media when offline. No
   inbound network listener or existing Tailscale identity is required.
4. Confirm the target hostname and exact disk list locally. Fresh install
   requires explicit erase confirmation. Existing pools, partial installation
   or conflicting device identity must lead to inspection or recovery.
   Reconciliation never invokes the partitioner.
5. Install the verified closure, persist the fresh installation key, set local
   login credentials and generate the machine ID, ZFS identity and signing
   keys. Complete firmware enrollment and Tailscale enrollment as required.
   Verify the signed boot, mounts and host health. Only then may this
   installation accept guest assignments.

For the gateway use the same pairing model and its own hardware plan. The
[shared host media](host-lifecycle.md#release-trust) supersede standalone
gateway publication. Automated pairing is still a design target. A running host cannot use an upgrade as an installation grant.

### Bootstrap and replacement

An installer generates an ephemeral challenge and a fresh installation key.
The signed, expiring response binds the challenge, public key, project,
logical host ID, system type, plan digest, approved release and installation
generation. The verified installer needs an independently trusted signer
pin. Verify possession and consume the challenge exactly once. Never pass a
bearer secret on the command line. A reboot before completion requires a
resumable verified transaction or a new pairing.

Use a signed enrollment receipt to confirm first boot. One logical host can
have only one active installation. Before replacing it, fence the old machine,
revoke previous access, verify denial, and advance the generation. Regenerate
machine-specific identities. Retain guest deployment IDs and recovery
histories. A reinstalled machine cannot recover authority from a hostname,
an old inventory or a copied host filesystem.

## Adding a guest

1. Add an entry to the [deployment inventory](deployment-contract.md) with
   a new ID, service, owner host, name, resources and policies. Use the same
   service for multiple independent deployments. CI validates the change and
   publishes a new attested inventory. No guest rebuild is required.
2. Run the proposed `nix run path:.#admin -- provision` and select the guest.
   Show the deployment name and ID, target installation fingerprint,
   protected volumes, resource allocation and schedule before confirmation.
3. The client reserves the ID, initializes one encrypted Borg repository,
   authorizes a fresh restricted append-only writer, and verifies the target
   identity and access. Record independent recovery material in 1Password.
   Read it back and check the repository ID and decryption before publication.
4. Encrypt the writer material and necessary Borg credentials to the assigned
   installation key. Sign and publish the assignment with the encrypted payload
   digest. The Mac can disconnect after verified publication, even if the
   host is temporarily offline. There is no workstation-initiated Incus action.
5. On boot, timer or Kafka notification, the host independently checks the
   current assignment and release. Under the existing lifecycle lock, recheck
   ownership, project, capacity, local absence, repository identity and fresh
   reservation. Create the container and independent volumes. Verify offline
   readiness, required application enrollment, health and the first complete
   verified backup before reporting protected status. Surface pending setup
   explicitly. A guest never needs the host's provisioning or Borg credentials.

### Authority and interruption

The administrator publishes authorization. The host reports observed state
separately. Each grant binds the deployment ID, project, service, protected
roles, owner, installation fingerprint and generation, repository ID, writer
fingerprint, verified escrow reference, operation ID and grant sequence.
Keep administrative keys, independent recovery credentials and signing
authority off the host. Revalidate the latest trusted assignment and
revocation state before accepting new authority. An older signed message
cannot reverse a transfer. The durable authority ledger, atomic publication,
freshness checks and transport still need implementation and acceptance tests.

| Observed evidence | Next action |
| --- | --- |
| Independently confirmed unused ID and active owner | Offer provisioning |
| New host without a first-boot receipt | Wait for pairing and verified boot |
| Missing lookup, mismatch, duplicate repository or revocation | Block new actions and investigate |
| Interrupted provisioning | Resume the same durable operation after checking external state |
| Current grant, fresh reservation, empty repository and no instance | Local creation |
| History exists and instance is absent | Explicit paired recovery, preserving newer writes |
| Current grant and healthy existing deployment | No administrative change |
| Record survives removal from Git | Preserve it for review and explicit retirement |

The simulator models these decisions after evidence collection. Its fixture
labels stand in for independently verified observations. It does not implement
the signer, installer, external integrations or continuous reconciler.
