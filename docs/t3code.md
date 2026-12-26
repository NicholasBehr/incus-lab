# T3 Code

T3 has one guest definition and one image for every instance. Choose the Incus
name at deployment (for example `t3-work` or `t3-personal`) and set
`user.service.project` to its actual `prod` or `test` project. The guest reads
that setting and its Incus metadata hostname on startup. Both OS and Tailscale
use the instance name; every instance advertises `tag:t3`. Missing metadata,
invalid names/projects and mismatched volume markers prevent service startup.

The pinned packages are in `guests/t3code/`: T3 CLI
0.1.16 and Codex 0.177.4. Both use complete upstream release archives; there is no
Electron removal patch. Git, GitHub CLI and Incus CLI are included. Cargo,
rustc, rustfmt and Clippy are installed directly in the guest. The repository's
`nix develop` shell remains available when you want the repo-pinned toolchain and
Nix formatters/linters; the guest has `nix-command` and `flakes` enabled. The
`project-bootstrap` skill summarizes checkout and
tooling setup; `incus-test` covers disposable Incus operations. Upgrade the
T3/Codex pins together after checking provider compatibility and running the
regression and disposable UI checks described in [tests](../tests/README.md).

The image includes the Chrome Headless Shell release expected by the pinned T3
server. Shared browser tabs and HTML render previews use the read-only copy
without a first-use download. When updating T3, check its browser version and
checksum against the pin in `guests/t3code/browser.nix`.

T3 and Codex upgrades are immutable image changes. Update their Nix pins, build
the replacement image, and have the operator redeploy through the backup-gated
root rotation workflow. Do not install replacement CLIs in persistent state or
override the provider's Binary path to bypass the image's pinned version.

The image installs `/etc/t3code/policy.json` with `auto` as the default execution
level for new threads. Users can override that default; existing threads retain
their selected mode. Policy changes take effect when the replacement image boots.

## State and access

The T3 container has an 8 GiB memory limit. Apply the 32 GiB production
project budget before increasing an existing guest from 4 GiB. With 26 GiB
allocated, retaining a stopped 8 GiB original during restore requires at
least 34 GiB of project quota. Plan temporary headroom before recovery.

New deployments allocate a 64 GiB replaceable root for the Nix store and build
scratch space, plus a 32 GiB independent persistence volume for workspaces and
service state. These are storage limits, not space preallocated to files. Existing
instances receive the target revision's allocations through `deploy upgrade`
after explicit confirmation of any mismatch, a verified backup and capacity checks.
Storage only grows; see [resource reconciliation](deployment.md#rotate-the-root).

The `t3code` account has stable UID/GID 33773. Its home is `/var/lib/t3code`.
Each exclusive `fast/NAME-persist` volume backs these paths:

- `.t3/userdata`: database, sessions, settings and attachments.
- `.t3/worktrees` and `projects`: workspaces, uncommitted changes and unpushed work.
- `.codex`, `.config/gh` and `.config/incus`: provider-managed mutable state.
- `/var/lib/tailscale`: root-owned network identity.

Caches and the rest of the home are disposable. Skills live in
`guests/t3code/skills/<name>/SKILL.md`, are registered in `t3codeSkills` in the
flake, and appear at `~/.agents/skills/<name>` through root-managed links. Root
rotation replaces modified skills and removes retired ones. Never copy skills
into persistence.

Git HTTPS authentication uses the declarative `/etc/gitconfig` helper for
GitHub and Gist. It invokes `/run/current-system/sw/bin/gh auth git-credential`,
which reads the enrolled account from the persisted `.config/gh` directory.
Git and `gh` are on the system PATH for agent login shells as well as the T3
unit. No token is embedded in Git configuration and no mutable `~/.gitconfig`
is needed. GitHub enrollment deliberately leaves `gitCredentialHelper` off:
the service supplies the helper instead of asking enrollment to write one.
After root replacement, check both `gh auth status --hostname github.com` and
`git config --show-origin --get-all credential.https://github.com.helper` as
the `t3code` account; a successful GitHub login alone does not verify Git pushes.

T3 listens on `127.0.0.1:3773`. The root-owned `service-tailscale-serve` unit configures
Tailscale HTTPS on port 443, with retries after network startup. The guest uses
`tag:t3`, Tailscale DNS and no SSH. T3 cannot access the raw `/persist` tree,
Tailscale state or its control socket. It can write only the declared state and
cache paths. There is no separate execution sandbox around the T3 account:
Codex can read T3 control state through its normal mapped path. Docker execution
is out of scope. Do not treat this service as isolation between mutually
untrusted agents, repositories or credentials.

The service shows T3 its own cgroup I/O pressure at `/proc/pressure/io`. This
avoids a false overload warning from unrelated idle host VM threads while still
counting T3 and Codex I/O stalls. Check the T3 UI after a root rotation; the
bind must succeed for `t3code.service` to start.

## Enrollment and health

After [provisioning](deployment.md), select project `prod` in the Incus UI,
open the instance, and open its **Terminal** as root. Check and enroll its
credentials, then verify service health:

```sh
enroll-service list
enroll-service enroll tailscale
enroll-service enroll codex
enroll-service enroll github
enroll-service enroll incus-test
enroll-service status
systemctl show incus-guest-persistence -p Result
systemctl is-active t3code tailscaled service-tailscale-activate service-tailscale-serve
curl --fail http://127.0.0.1:3773/
tailscale serve status
```

Alternatively, open the same guest shell from the host (replace `t3-work` with
your instance name):

```sh
sudo incus --force-local exec t3-work --project prod -- /run/current-system/sw/bin/bash -l
```

Enter tokens only at interactive provider prompts. The Incus enrollment CLI
prints the host-local command for a one-time client certificate token scoped to
`test` and named for this guest; never grant it host administration or a
production project.
The Tailscale machine name must match the Incus name. If the tailnet already
uses that name, Tailscale may assign a numeric suffix; enrollment rejects it.
Free the intended name in the Tailscale admin console before proceeding. If a
device identity was revoked, rerun `enroll-service enroll tailscale` from the
host-local guest console and type `replace` only after checking the reported
mismatch. This logs out the old identity and requests a new interactive login;
an ordinary offline period does not automatically erase the persisted identity.
Automatic activation checks that a node key exists and login is not pending before
calling `tailscale up`; a machine-key state file alone is insufficient. This keeps
its retry loop from replacing an operator's pending enrollment flow.
Tailscale reachability to the Incus host does not grant host or project authority.
Use T3's installed CLI help for its current pairing procedure; keep its own
session authentication enabled. Verify browser pairing and a Codex file edit
through the tailnet URL after every package upgrade.

## Tested limits

Disposable testing on 2026-12-08 verified root rotation, identity and workspace
retention, tailnet HTTPS, synthetic authentication/revocation and WebSocket access,
and a Codex file edit through T3. Codex required `security.nesting=true` on the
test container. Production provisioning must explicitly accept that setting;
keep `security.privileged=false`.

Filesystem probes denied raw backing-path/Tailscale access and mount namespace
entry, but confirmed the shared-account control-state access described above.
No container-to-host exploit test proves an escape boundary. A local encrypted
Borg restore recovered the T3 databases and workspace; container UID translation
was necessary when populating a fresh volume (see [restore](restore.md)).

In that rehearsal, the enrollment CLI verified existing disposable Tailscale,
Codex and test-only Incus credentials after rotation. First-time enrollment
for all providers and GitHub authentication with a disposable account remain
separate release acceptance checks.

### Terminal shell

The service account uses interactive Bash and the server receives its absolute
path in `SHELL`. T3 uses that variable to choose the web terminal's shell; an
inherited `nologin` shell exits as soon as the terminal opens. The shell and
server environment are part of the immutable image. Shared dependency pins are
documented in [dependencies](dependencies.md).

## Read-only production observations

T3 2.4.1 runs the observer and credential rotation in Rust. It retains
the existing SQLite cache and watch tables, credential slots and CLI.
An enrolled reader needs no new credentials for this patch.

For new installations, update the host and workstation first. Review and
install Kafka 5.0.1 and T3 2.4.1 or newer. On the pinned workstation finish `deploy setup kafka` and
run `sudo enroll-service enroll kafka` on each publisher host. Add `tag:kafka-reader` alongside `tag:t3` using
the [reader policy](kafka.md#one-broker-for-multiple-hosts). Then run
`deploy setup t3-lab kafka` from the workstation targeting the T3 host.
Replace t3-lab with the actual T3 instance name. Alternatively, in the T3
guest shell run `sudo enroll-service enroll kafka`, then check
`sudo enroll-service status kafka` and capture the state with
`deploy resume t3-lab` from the workstation. Use the
[broker policy editor](kafka.md#manage-topic-permissions) to narrow
read access and repeat the guest shell enrollment to refresh the selected topics. Enrollment enables
automatic diagnostics on that instance. Use one designated observer to
avoid duplicate reports.

During workstation setup the host checks the T3 guest identity under the lifecycle lock. The
guest discovers the shared broker over Tailscale. The broker issues
a dedicated SCRAM-SHA-512 principal with literal read grants for seven
Incus topics and github.releases.v1. No consumer group grant is needed.
A systemd probe authenticates over TLS before switching slots. The guest
checks for renewal twice daily and rotates after 90 days. Repeat setup
after restoring either side or for immediate rotation. Inspect a failed
lifecycle marker before retrying. A rollback to an older Kafka image
requires matching pre-enrollment data. Preserve newer writes first.

The root-only directory `/persist/observer-client` holds the active secret.
Only the dedicated feed and probe receive loaded client credentials. T3
reads the SQLite projection in `/var/lib/incus-observe` and stores watches
under its own userdata. Treat everyone with T3 account access as trusted
to see cached telemetry and manage watches. No production Incus token
is installed. Keep `incus-test` restricted to test.

```console
observe status
observe health paperless
observe history paperless --since 24h
observe watch backup --host incus-lab --until completed
observe watch health --guest paperless --until healthy
observe watches
observe watches --all
observe cancel 1
```

Use `--host incus-lab` on reads and watches to select the source. The
allowlist currently contains only incus-lab. GitHub hints appear on the
first source. Fresh state requires an allowed source, valid record and
timestamp, and matching current inventory for guests. Stale rows describe
the past. The cache starts with at most 512 offsets per topic, resumes
locally after restarts, and retains roughly 50,000 historical samples or
seven days, trimming earlier under space pressure. Kafka compaction and
sampling can hide transitions. Backup and deploy watches match newly
finished jobs seen in operations, including manual runs. Health and
deployment watches match a new qualifying observation. Watches expire
after seven days. The history command reads only the local cache.

Register one-shot watches inside a T3 conversation. The shell supplies
`T3CODE_THREAD_ID`. The dispatcher queues a follow-up there through the
local T3 MCP server. End the turn after registration. Pending approvals
and questions stay pending. There is no custom watch badge. Use
`observe watches` for this conversation or `observe watches --all` for
all conversations and independent diagnostics. This filter is a convenience
among users sharing the T3 account. Only waiting watches can be cancelled.

The observer uses the local CLI to issue a 30-second bootstrap session
and pairs an auto-level MCP client using PKCE on loopback. The resulting
bearer lives in dispatcher memory. T3 controls access to higher permission
threads. A missing, archived or settled destination at preflight blocks
delivery. Closing a thread and sending are separate operations and can race.
A sent receipt means T3 accepted the message. It does not prove model completion.

The dispatcher makes up to five attempts over 15 minutes with the same
request ID. After a restart or credential renewal, an interrupted send
requires exact evidence in the last 20 items. Otherwise delivery becomes
`uncertain`, including when the message may still be queued. Inspect the
conversation before re-registering. Earlier watches with no origin retain
their original standalone behavior. Rolling back leaves matched thread
deliveries pending. Cancel waiting watches before rolling back because
older dispatchers cannot interpret their bindings.

The diagnostic rules in `guests/t3code/observer.nix` cover recent failed
backup jobs and five minutes of continuously observed unhealthy state.
The dispatcher checks every ten seconds and coalesces these independent reports. It targets
the existing `/var/lib/t3code/projects/incus-lab` checkout. A dedicated
thread requires a configured project model.
Only fixed diagnostic prompts and validated identifiers cross that boundary.
T3 uses the project's configured provider and permissions. The read-only
prompt provides guidance only. Allow for inference costs.
Delivery is limited to six batches per hour. Pending requests expire after
15 minutes. Inspect uncertain attempts with `observe watches` before
retrying manually. Stop observe-dispatch.service to suspend delivery
until restart. An independent external probe is needed for host outages.
