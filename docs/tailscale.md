# Tailnet policy

The host uses `tag:incus-host`, T3 uses `tag:t3`, and applications use
`tag:app`. Apply the grants before [enrolling the host](installation.md).
Review older rules because grants are additive. T3 linked environments and the
host's Incus API use private HTTPS on TCP 443.

```hujson
{
  "groups": {
    "group:infra-admins": ["NicholasBehr@github"],
    "group:users": ["NicholasBehr@github"]
  },
  "tagOwners": {
    "tag:incus-host": ["group:infra-admins"],
    "tag:t3": ["group:infra-admins"],
    "tag:app": ["group:infra-admins"]
  },
  "acls": [],
  "grants": [
    {
      "src": ["group:infra-admins"],
      "dst": ["tag:incus-host"],
      "ip": ["tcp:22", "tcp:443"]
    },
    {
      "src": ["group:infra-admins"],
      "dst": ["tag:t3"],
      "ip": ["tcp:443"]
    },
    {
      "src": ["group:users"],
      "dst": ["tag:app"],
      "ip": ["tcp:443"]
    },
    {
      "src": ["tag:t3"],
      "dst": ["tag:t3", "tag:incus-host"],
      "ip": ["tcp:443"]
    }
  ],
  "ssh": [
    {
      "action": "check",
      "src": ["group:infra-admins"],
      "dst": ["tag:incus-host"],
      "users": ["admin"]
    }
  ],
  "tests": [
    {
      "src": "NicholasBehr@github",
      "proto": "tcp",
      "accept": ["tag:incus-host:22", "tag:incus-host:443", "tag:t3:443", "tag:app:443"],
      "deny": ["tag:incus-host:8443", "tag:app:22"]
    },
    {
      "src": "tag:t3",
      "proto": "tcp",
      "accept": ["tag:t3:443", "tag:incus-host:443"],
      "deny": ["tag:t3:22", "tag:incus-host:22", "tag:app:443"]
    },
    {
      "src": "tag:app",
      "proto": "tcp",
      "deny": ["tag:app:443", "tag:t3:443", "tag:incus-host:22"]
    }
  ],
  "sshTests": [
    {
      "src": "NicholasBehr@github",
      "dst": ["tag:incus-host"],
      "check": ["admin"],
      "deny": ["root"]
    }
  ]
}
```

`tag:t3` belongs only on T3 nodes. No grant permits other service tags to
initiate connections to each other. The future `group:users` to `tag:app` grant
permits user HTTPS access without granting app-to-app traffic. Keep T3's web UI
operator-only: its sessions share one service account and credentials. If a new
service needs a peer, add a specific role-to-role grant and tests rather than
adding it to `tag:t3`. The Incus API separately requires a project-restricted
client certificate; tailnet reachability alone is not authorization.

Test the target policy in the Tailscale editor before saving it. SSH check mode
requires reauthentication; sudo separately needs the local administrator
password.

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
