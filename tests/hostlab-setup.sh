#!/usr/bin/env bash
# Fresh-host provisioning only. Never adopts existing services or credentials.
set -euo pipefail
umask 077
[[ -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
[[ $# == 1 ]]
image=$1
[[ ! -e /root/borg-backup-key && ! -e /root/borg-hostlab-key && ! -e /root/borg-passphrase ]]
for project in prod test; do
  [[ $(incus list --project "$project" --format json | jq length) == 0 ]]
done
address=10
for name in hostlab-app hostlab-db hostlab-stopped; do
  secondary=bulk
  [[ $name != hostlab-stopped ]] || secondary=fast
  incus init "$image" "$name" --project prod -c limits.cpu=1 -c limits.memory=512MiB -d root,size=4GiB
  for role in persist persist-data; do
    pool=fast
    [[ $role != persist-data ]] || pool=$secondary
    incus storage volume create "$pool" "$name-$role" --project prod size=512MiB
    incus config device add "$name" "$role" disk pool="$pool" source="$name-$role" path="/$role" --project prod
  done
  incus config device override "$name" eth0 ipv4.address="10.78.0.$address" --project prod
  address=$((address + 1))
  incus start "$name" --project prod
  incus exec "$name" --project prod -- sh -ec 'echo primary >/persist/marker; echo secondary >/persist-data/marker; rm -f /etc/resolv.conf; printf "nameserver 1.1.1.1\n" >/etc/resolv.conf'
done
incus stop hostlab-stopped --project prod --timeout 60
# Export/import works even when the local Incus daemon has no network listener.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if ! incus image info "$image" --project test >/dev/null 2>&1; then
  incus image export "$image" "$work/image" --project prod
  incus image import "$work"/image* --project test
fi
incus init "$image" borg-server --project test -c limits.memory=512MiB -d root,size=4GiB
incus config device override borg-server eth0 ipv4.address=10.78.0.3 --project test
incus start borg-server --project test
incus exec borg-server --project test -- sh -ec '
  rm -f /etc/resolv.conf
  printf "nameserver 1.1.1.1\n" >/etc/resolv.conf
  apt-get update -qq -o APT::Update::Error-Mode=any -o Acquire::Retries=2
  DEBIAN_FRONTEND=noninteractive apt-get install -y -qq openssh-server borgbackup
  useradd -m -s /bin/sh borg
  install -d -o borg -g borg -m 700 /home/borg/.ssh
  systemctl enable --now ssh
'
ssh-keygen -q -t ed25519 -N '' -f /root/borg-backup-key
ssh-keygen -q -t ed25519 -N '' -f /root/borg-hostlab-key
printf 'synthetic-only-hostlab-passphrase\n' >/root/borg-passphrase
printf 'restrict,command="borg serve --append-only --restrict-to-path /home/borg" %s\n' "$(cat /root/borg-backup-key.pub)" >"$work/authorized_keys"
printf 'restrict,command="borg serve --restrict-to-path /home/borg" %s\n' "$(cat /root/borg-hostlab-key.pub)" >>"$work/authorized_keys"
incus file push "$work/authorized_keys" borg-server/home/borg/.ssh/authorized_keys --project test
incus exec borg-server --project test -- chown borg:borg /home/borg/.ssh/authorized_keys
incus exec borg-server --project test -- chmod 600 /home/borg/.ssh/authorized_keys
key=$(incus exec borg-server --project test -- cat /etc/ssh/ssh_host_ed25519_key.pub)
printf '10.78.0.3 %s\n' "$key" >/root/borg-known-hosts
export BORG_REPO=ssh://borg@10.78.0.3/./repo
export BORG_PASSCOMMAND='cat /root/borg-passphrase'
export BORG_RSH='ssh -i /root/borg-hostlab-key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/root/borg-known-hosts'
export BORG_BASE_DIR=/var/cache/incus-backup/borg
borg init --encryption=repokey
systemctl start backup-guests.service
printf 'synthetic SSH repository and running/stopped fast/bulk fixtures provisioned\n'
