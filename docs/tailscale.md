# Tailnet policy

Merge this fragment into the tailnet's existing policy; replace the example identity:

```json
{
  "groups": {
    "group:lab-admins": ["replace-with-your-admin@example.com"]
  },
  "tagOwners": {
    "tag:incus-host": ["group:lab-admins"]
  },
  "grants": [
    {
      "src": ["group:lab-admins"],
      "dst": ["tag:incus-host"],
      "ip": ["tcp:22", "tcp:443"]
    }
  ],
  "ssh": [
    {
      "action": "check",
      "src": ["group:lab-admins"],
      "dst": ["tag:incus-host"],
      "users": ["admin"]
    }
  ]
}
```

Remove/limit existing broad allow rules that also match this host. Grants are
additive: a narrow grant does not override allow-all. Test permitted and denied
identities in the Tailscale policy editor. SSH check mode requires reauthentication;
sudo separately needs the local administrator password.

Enroll interactively, assign the tag and check node key expiry explicitly.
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
