# Tailnet policy

[tailnet.hujson](../tailnet.hujson) is the policy to review and paste into the
Tailscale access controls editor. Git changes do not update the live tailnet.
Run the editor's tests and review the access preview before saving.

## Migrating existing devices

Home Assistant, Immich, Nextcloud and Paperless 3.0.0 require their own
tags. This is a manual upgrade even when automatic minor updates are enabled.
For fresh installations use the checked-in policy directly.

1. For existing 2.x machines, add the new tag owners to the live policy.
   Keep the old tag owner and grants for now. Save a copy for recovery.
2. In Machines, **add** the matching tag to each existing node alongside
   `tag:app`. Use `tag:home-assistant`, `tag:immich`, `tag:nextcloud` and
   `tag:paperless` respectively, even when the instance name differs.
   Retain the existing node and its `/persist/tailscale` state.
3. Assign `tag:apple-tv` to the TV if using the integration.
   [Tagging a user-owned device](https://tailscale.com/docs/features/tags)
   replaces user ownership and its group permissions. The policy keeps only
   Home Assistant as a source and omits gateway test access.
4. Apply the new grants and tests while retaining the temporary
   `"tag:app": ["group:infra-admins"]` entry in `tagOwners`. Verify host SSH
   and HTTPS, application access and Apple TV control.
5. [Upgrade](deploy-console.md) one guest at a time. Verify its identity,
   `enroll-service status tailscale` and HTTPS URL after network release.
   Offline health alone cannot verify tailnet access. Keep both tags through
   the rollback window. Once all four have migrated, remove `tag:app` from
   the machines, then apply the complete checked-in policy.

For rollback, restore the old tag owner and add `tag:app` back to the affected
machine **before** booting its old root. The tag change needs no database or
volume conversion. Follow the [paired recovery procedure](service-contract.md#offline-upgrades-and-recovery)
if restoring application data. Keep the new service tag to retain HTTPS access.

`group:users` and infrastructure admins share Immich, Nextcloud and future
Jellyfin access. Edit the destination list in the shared HTTPS grant to
change that audience. For a smaller audience use a separate group and grant.
Grants are additive. The operator belongs to both groups, so verify isolation
with a separate non-admin identity.

T3 uses private HTTPS for linked environments and Incus, which also requires
a project-restricted client certificate. Keep the T3 UI operator-only because
sessions share credentials. Only the host accepts Tailscale SSH. SSH check
mode and the local sudo password are separate checks. See
[media enrollment](media-services.md#interactive-enrollment).

## Incus management

Enable MagicDNS and HTTPS certificates in the tailnet. Issuance publishes the
full host name in Certificate Transparency logs. After host enrollment, open
`https://incus-lab.<tailnet>.ts.net/ui/` from an authorized client. The
certificate requires the full name. Serve forwards tailnet TCP 443 to Incus
on loopback port 8443, where Incus terminates TLS and authenticates clients.

- **Browser.** Use **Generate** in the UI to download a public `.crt` and a
  private `.pfx`. Register the public certificate on the host with
  `sudo incus config trust add-certificate /path/to/incus-ui.crt`. Import
  the `.pfx` into the client browser and restart it.
- **CLI.** On the host, run
  `sudo incus config trust add CLIENT --restricted --projects PROJECT`.
  On the client, run `incus remote add lab https://incus-lab.<tailnet>.ts.net:443`
  and enter the token when prompted. Reserve unrestricted certificates for
  host administration. [Incus authentication reference](https://linuxcontainers.org/incus/docs/main/authentication/)

If the endpoint is unavailable, inspect `tailscale serve status` and
`sudo journalctl -u incus-tailscale.service -b`. After correcting tailnet
settings, restart `service-tailscale-activate.service` and
`service-tailscale-serve.service` if needed. Certificate renewal runs every
12 hours after the initial boot-time check. Failures retry after five minutes
and keep the installed certificate intact. Preserve raw TCP forwarding so
Incus receives the client certificate.

## Shared service configuration

Host and guests use `modules/nixos/service-tailscale.nix`. Its package selection
is shared by the daemon, enrollment CLI, activation helper and Serve commands.
Normally bump Tailscale by updating the pinned nixpkgs input in `flake.lock`;
keep any dedicated package override in the shared module. Guest definitions
only declare their state directory, tag, settings and HTTPS path/upstream map.

The module keeps `tailscaled` available for enrollment. Its private activation
helper brings an existing node online without replacing pending login or device
approval. Serve checks `enroll-service status tailscale`, plus `guest-state
status` in guests. Other declared credentials do not gate network access.
The host uses normal NixOS persistence ordering and does not install `guest-state`.

The host declares TCP 443 forwarding to Incus through this shared module, keeping
TLS termination and client-certificate authentication inside Incus. The separate
`incus-tailscale` timer only renews the Incus server certificate; it does not
configure Serve. Guests normally declare HTTPS path routes instead.
