---
name: incus-test
description: Deploy, test, inspect, and remove disposable Incus containers or VMs from T3 Code through the restricted lab-test remote. Use when asked to create or destroy a test guest.
---

# Incus test guests

Use this skill for agent-managed guests on the Incus lab. The operator has
authorized creating and destroying containers and VMs in the `test` project
without another permission request. This does not authorize changing `prod`,
`default`, the host, backup repositories, or another task's test resources.

The remote is `lab-test`. Enrollment derives the Incus host URL from this
guest's Tailscale FQDN and the `incus-lab` service name.
Tailscale permits this T3 node to reach TCP 443. Incus authorization comes
separately from a server-side client certificate restricted to `test`.
The operator enrolls that certificate at runtime; its private key and Incus
configuration live in `~/.config/incus`, outside this release-managed skill.
Never place a trust token, private key, or certificate in the image, Nix store,
repository, command arguments, chat, or logs.

Before the first mutation in a new environment, check that `lab-test` uses the
expected HTTPS endpoint, that `incus project show lab-test:test` succeeds, and
that `incus project show lab-test:prod` is denied. If the remote or credential
is missing, ask the operator to perform enrollment. If `prod` is readable,
stop: the credential is too broad. Selecting `--project test` is not a security
boundary; the server-side restriction is. If the endpoint name does not
resolve, check Tailscale DNS state rather than pinning a peer IP.

Use `lab-test:` on remote resource names and `--project test` on commands.
Never change the CLI's default remote or project. Prefer ephemeral guests for
short tests. Use a distinct task-specific name, bounded CPU, memory and root
storage, and only test-project images, profiles, networks and volumes. For a
persisted test guest, use independent or dependent test volumes as the task
requires. Do not reuse a production volume, repository, Tailscale identity,
backup credential or recovery journal.

For a request to deploy and then remove a disposable test guest, choose an
available test-project image and an unused task-specific name after inspecting
the remote. The operator need not supply a production build artifact or name
unless their request calls for a particular image or guest. Use the remote
Incus CLI, not the local Incus socket or production `service-deploy` runbook.

Inspect existing names before creation. You may stop and remove resources
created for the current task, or resources the user explicitly named for
removal. Confirm project, name, and attached volumes immediately before
deletion. Leave unrelated test guests alone. Report what was created, tested,
and left running. For service lifecycle or backup work, follow the repository's
service contract and host locking procedure; this credential does not provide
host-local backup or production access.
