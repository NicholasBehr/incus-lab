# Tailnet policy

The replacement lab uses groups for people and tags for device roles. The
current host has `tag:incus-host`. Future T3 Code environments use `tag:t3`;
future user-facing services use `tag:app`. T3's [linked environments](https://github.com/pingdotgg/t3code/blob/main/docs/user/remote-access.md#link-another-environment)
connect to each other's HTTPS address. With Tailscale Serve on 443, only TCP
443 is required between T3 nodes. Links are one-way unless explicitly linked
back; the same-tag grant below allows either direction once linked. T3 also
uses the Incus API through this host's private HTTPS address on TCP 443.

The target policy is below. Add the new `tag:incus-host` access before enrolling
the host. Retain old lab rules until their devices are retired, then remove the
obsolete grants, tags and tests. Grants are additive; an old broad grant can
still permit traffic absent from this target policy.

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

On the installed host, run `sudo enroll-service enroll tailscale` to enroll
interactively with `tag:incus-host`, then check node key expiry explicitly.
Adding a tag after enrollment does not necessarily disable expiry. Persisted
Tailscale state avoids repeated enrollment. Future automated installs can use a
short-lived single-use tagged auth key supplied as a runtime secret, never in
Git, a Nix string, an image or the Nix store.

Enable MagicDNS and HTTPS issuance. HTTPS needs the full `.ts.net` name even
when a short name resolves. Public certificate issuance publishes that name in
Certificate Transparency logs.

Incus authenticates clients independently. Never enroll the server certificate
as a trusted client. Use individual, project-restricted certificates. No relay,
exit node or subnet routes are configured.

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
