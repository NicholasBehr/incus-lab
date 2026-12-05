---
name: incus-test-deploy
description: Deploy and exercise disposable workloads in this lab's Incus test project from the T3 VM. Use for authorized test-project VM or container trials, not production changes.
---

# Incus test deployment

The `lab-test` remote reaches the Incus host over Tailscale HTTPS. Its client
certificate belongs to this T3 instance and is restricted by the server to the
`test` project. The credential and CLI config are in the persistent
`t3code` home. The Incus client and this skill are supplied by the replaceable
root image.

Before the first mutation in a session, check `incus project list lab-test:`
and confirm `incus project show lab-test:prod` is denied. If either check does
not match, stop and ask the operator to repair enrollment. Never use another
management remote, a local Incus socket, or a different client certificate to
get around that boundary.

Use `lab-test:` and `--project test` explicitly for instance, image, volume,
and snapshot commands. The server-side certificate restriction is the security
boundary; the CLI's selected project is only a default. Inspect the test
project's memory, CPU, disk budget, default profile, and existing instances
before allocating resources. Use a unique task-owned name. Prefer ephemeral
instances for disposable tests; stopping one deletes it. Do not attach or
modify `t3-test-persist`, the T3 root, or another task's resources.

Perform the deployment or test the user requested, capture the image and
instance identity plus observed result, then clean up only resources created
for that task. Do not publish a service outside the tailnet or deploy to
`prod` without a separate user request and credential boundary.

If `lab-test` is absent or untrusted, ask the operator to run
`t3-incus-enroll` interactively. Do not put trust tokens or private keys in
commands, logs, workspaces, or repository files.
