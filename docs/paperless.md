# Paperless-ngx

`paperless` is a native NixOS Incus container using Paperless-ngx **3.6.0**,
PostgreSQL **19.0**, Redis **8.12.2** over a Unix socket, Apache Tika **4.3.0**
and Gotenberg **9.13.1**. Python **3.14.10** runs the application; Tika uses
Java 25. Shared system and application pins are described in [dependencies](dependencies.md).
There is no Docker/OCI runtime. The Python runtime uses the upstream release's
`pyproject.toml` and `uv.lock`, including its
CPU wheels; uv2nix and the build tools are pinned in `flake.lock`. All dependencies
and the frontend are installed in the root artifact, with no runtime pip/npm
installation. AI libraries are upstream dependencies but AI is disabled and no
backend or credentials are configured.

## Storage and sizing

| Independent filesystem volume on `fast` | Guest path | Contents |
| --- | --- | --- |
| `NAME-persist` (16 GiB initially) | `/persist` | PostgreSQL cluster, Paperless application state/index/classifier, signing secret, broker queue, Tailscale identity |
| `NAME-persist-data` (100 GiB initially) | `/persist-data` | `media/` originals and archive PDFs; `consume/` pending imports |

The initial root is 16 GiB, with two CPUs and 4 GiB RAM. OCR uses one task worker
and two page-processing threads; adjust after measuring the actual workload.
Volumes remain exclusive and survive instance deletion. They are mounted by
Incus, not created on the root. The runtime identity and both mount markers are
validated before PostgreSQL, Redis, Tailscale or Paperless starts. Paperless and
PostgreSQL use NixOS's fixed service IDs; Redis has the explicit ID 33801.
Do not change these IDs when upgrading an existing volume.

Keep the original files and generated PDFs together under `media/`; never edit
that tree externally. Uploads and local consumption are available initially.
Nextcloud WebDAV integration is deferred: a later importer should download into
a temporary file, atomically hand a complete file into `consume/`, and delete the
Nextcloud source only after confirmed successful ingestion. A two-way sync that
interprets every local deletion as success can lose inputs.

## Document processing

German and English OCR (`deu+eng`) and German search stemming (`de`) are enabled.
`auto` OCR preserves born-digital text and OCRs image scans; archive generation is
`auto`, with PDF/A output for scans. Cleaning uses `clean`, with the original file
retained. Disable scanner OCR when possible. Poor existing OCR can be selectively
reprocessed using `redo`; it is not the global default because digital documents
also contain useful text layers. The default timezone is `Europe/Berlin`.

LibreOffice formats use local Tika and Gotenberg, both bound to loopback. Gotenberg
has Chromium routes and remote `downloadFrom` disabled. Email polling is disabled,
no mail accounts are provisioned, and consume ignores `.eml`/`.msg`; email ingestion
is outside this configuration. Temporary `.part`/`.tmp` inputs are ignored. Incoming
duplicates are not silently deleted. AI and remote OCR have no configured backend.
The standard local classifier remains available. Admin UI application settings can
override environment defaults; review those overrides during upgrades, especially
before enabling AI or remote processing.

## Provision and enroll

Follow [deployment](deployment.md), selecting `paperless` in **Build guest** after
main CI passes. The same reproducible image accepts any service name with
`user.service.project=prod` (operator) or `test` (disposable rehearsal). The deployment
CLI provisions and validates both independent volumes on `fast`, initializes their
markers, then checks all application services and loopback HTTP health. Health does
not depend on enrolling a Tailscale identity or creating an administrator.

In the Incus UI, select project `prod`, open the instance's **Terminal** as root,
then enroll and check its credentials:

```sh
enroll-service list
enroll-service enroll tailscale
enroll-service status
systemctl restart service-tailscale-activate service-tailscale-serve
paperless-manage createsuperuser
tailscale serve status
```

Tailscale uses `tag:app`, persists its identity in `/persist/tailscale`, and resumes
it after root replacement. Enable tailnet HTTPS and permit users to reach this tag
on TCP 443 as described in [tailnet policy](tailscale.md). Serve obtains the enrolled
FQDN, supplies Django's canonical URL/allowed hosts/CSRF origin through a runtime
file, and restarts the web unit to load them. The app requires its own login in
addition to Tailscale access. No guest SSH or public/LAN application listener is
configured. Tika, Gotenberg, PostgreSQL and Redis have no external ingress.
The signing secret is generated once in root-owned `/persist/secrets/paperless.env`, is shared by all app
units, and never appears in Git, the image, or the Nix store.
On first boot, `paperless-secret-key` must wait for `paperless-state` to create
this file. Serve starts after the web unit and uses `Wants=` because it restarts
that same unit while applying the tailnet URL. A `Requires=` dependency here
would propagate that restart back to Serve and can exhaust the web start limit.
Before configuring the route, Serve checks that the restarted web worker
answers on loopback with the enrolled hostname and HTTPS forwarding header.

### Enrollment troubleshooting

Automatic activation only runs `tailscale up` for an existing node identity. A
machine-key state file can exist before enrollment completes; it is not evidence
of an enrolled node. The shared Tailscale activation helper checks `HaveNodeKey` and the backend
state first and leaves pending interactive login/device approval unchanged.

To retry enrollment from the operator's guest console, interrupt the waiting
command and run:

```sh
systemctl stop service-tailscale-activate
enroll-service enroll tailscale
# Open and approve the new link; wait for the command to finish successfully.
systemctl restart service-tailscale-activate service-tailscale-serve
enroll-service status tailscale
tailscale status --json | jq '{BackendState, Health, Self: (.Self | {Online, DNSName, Tags})}'
```

Stopping activation leaves `tailscaled` available with its persisted identity. If
enrollment still waits, inspect `tailscaled` logs and the
Tailscale admin console for device approval, tag authorization or connectivity
errors. Do not repeatedly log out or delete the state file to diagnose this.

## Upgrade and recovery

The fresh-setup stack uses PostgreSQL 19 and Tika 4. Paperless's parser is patched
to stream document bytes to Tika's `/rmeta/text` and `/meta` endpoints and normalize
Tika 4's content metadata for the application. Office conversion uses Gotenberg
9's `nativePdfa` field and preserves authored document fields with
`updateIndexes=false`. The complete Tika distribution,
including its libraries and plugins, is packaged in the image. Its worker heap is
limited to 512 MiB, with one worker and explicit task/progress timeouts.

Update the exact version and source hash in `guests/paperless/package.nix`, copy the
matching release's `pyproject.toml` and `uv.lock` into `guests/paperless/python/`, and
refresh the frontend pnpm hash. The package build compares both Python metadata
files against its source and refuses mismatches. Conversion service versions are
shared through `lib/package-updates.nix`; Tika's distribution is pinned in
`guests/paperless/tika.nix`.

Rehearse ingestion and migrations with synthetic data, then rotate through
`deploy-guest rotate` on the operator's host. The fresh verified off-host backup
must include **both** owned volumes at one quiesced recovery point. The CLI snapshots
both volumes with the same pre-upgrade point while the instance is stopped, retains
the previous root, rebuilds, and checks health. A missing volume, wrong source,
shared volume or changed topology blocks rotation before shutdown.

Paperless's scheduler automatically applies database migrations before the web,
consumer and workers start. Treat a release as potentially incompatible with the
previous database/index format unless its release notes and rehearsal establish
otherwise. Never downgrade only the root against a migrated database. Recovery
pairs the previous image with both volumes from the same verified backup or local
pre-upgrade snapshot; follow [restore](restore.md) with the service stopped. A
restore discards writes after that point. The off-host capture predates the final
shutdown, so intervening writes may be lost in off-host recovery. Local pre-upgrade
snapshots retain the later shutdown state. Failed upgrades never restore data
automatically; retain the image/backup/snapshots and resolve any lifecycle marker
only after inspection.

## Verification

Build `paperless-container-image` and `paperless-container-metadata`; run the
`paperless-guest`, deploy-guest checks and source/workflow checks. Use only the
restricted `lab-test` remote for agent deployments. For application and dependency
upgrades, rehearse directly in the Incus host's `test` project through `lab-test:`;
no nested host is needed. Use a task-specific non-ephemeral container with bounded
CPU, memory and root storage, `user.service.project=test`, and two independent
test-owned volumes on `fast`. Attach them at `/persist` and `/persist-data`, then
run `guest-state prepare --initialize` in the guest to initialize the volume markers.
Restart the guest and check the units and HTTP endpoints in
[`deployment.nix`](../guests/paperless/deployment.nix) without manually starting
any services. Before enrollment, create `/run/paperless-disposable-test` and
run [the Serve rehearsal](../tests/paperless-serve.sh) with Bash as guest root.
It substitutes a synthetic Tailscale CLI only inside the activation and Serve
units and verifies the route and HTTP response. Reboot the disposable guest
afterwards to discard the runtime overrides and synthetic URL. This check
does not exercise tailnet DNS, certificate issuance or client connectivity.

Do not enroll a production Tailscale identity. Seed synthetic documents on the
previous release, stop the test guest normally, rebuild its root with the new
image while retaining both volumes, and run `verify` below. Inspect and remove
only that rehearsal's guest, volumes and imported images when finished.

On a 4 GiB T3 development guest, build release images sequentially with
`--max-jobs 1 --cores 1`. The frontend limits Angular to one worker and a
1536 MiB Node heap. To release Nix evaluation memory before compilation, first
save the derivation paths, then realize them in a separate process:

```sh
nix path-info --derivation \
  "path:$PWD#paperless-container-image" \
  "path:$PWD#paperless-container-metadata" > /tmp/paperless-derivations
xargs -r nix-store --realise --option max-jobs 1 --option cores 1 \
  < /tmp/paperless-derivations
```

Do not compile old/new frontends or run full flake checks concurrently on that
guest: memory exhaustion can also kill the running T3 service. Stop the build
if the guest's cgroup `memory.events` reports new OOM kills; the operator can
increase the development guest's memory if needed.

For real host lifecycle and backup validation, use
[the synthetic backup lab](backup-testing.md), with enough `fast`
pool space for the larger Paperless root. The generic `deploy-guest-live.py`
fixture accepts `guests/paperless/deployment.nix` and checks both volume snapshots
and retained files, targeted Borg backup, and failed/stale backup refusal.

Inside an identified disposable guest, create `/run/paperless-disposable-test`,
push `tests/paperless-smoke.py`, and run it using the package's `pythonEnv` interpreter
with `seed`. It checks authentication/revocation, digital PDF text, image OCR,
LibreOffice ODT conversion, PDF/A-2/PDF/A-3/plain PDF export profiles, Tika
metadata, German search and consume removal. After rebuilding
that same guest root with the same volumes, recreate the runtime marker and script
and run `verify` to check database IDs, document hashes and removal of root-only
state. Then run `extend` on the upgraded root to import another synthetic PDF,
scan and ODT using the same consume filenames, check search across old and new
documents, and verify that the original files remain intact. This exercises the
upgraded OCR, Tika and Gotenberg stack as well as migration of existing state.
The script accepts test identities; the marked nested host fixture can
explicitly authorize its synthetic `prod/deploy-fixture` identity. Ordinary
production identities are refused. Synthetic credentials must not
be reused for deployment. Run the lab's container and VirtioFS VM restore tests
when changing shared storage/lifecycle behavior.
