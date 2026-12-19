#!/usr/bin/env bash
# Run from the checkout inside a fresh backup-lab VM after hostlab-setup.sh.
# Discard the outer VM afterwards. Everything here, including prod, is synthetic.
set -euo pipefail
umask 077
[[ $# == 2 && -f /etc/incus-backup-synthetic-host-lab && $(hostname -s) == backup-guests-lab ]]
[[ ! -e /etc/deploy-guest.json && -f /root/borg-hostlab-key && -f /root/borg-passphrase ]]
name=hostlab-immich
runner=$(systemctl show backup-guests.service -p ExecStart --value | sed -n 's/.*path=\([^ ;]*\).*/\1/p')
[[ -x $runner ]]
git_path=$(nix-store -qR "${runner%/bin/backup-guests}" | grep -E '/[a-z0-9]+-git-[0-9.]+$')
export PATH="$git_path/bin:$PATH"
labIncus() { incus --force-local --project prod "$@"; }
guest() { labIncus exec "$name" -- sh -lec 'exec "$@"' sh "$@"; }
locked() { "$runner" with-lock -- incus --force-local --project prod "$@"; }
[[ $(labIncus list --format json | jq --arg name "$name" '[.[] | select(.name==$name)] | length') == 0 ]]
work=$(mktemp -d /var/tmp/immich-lab-XXXXXXXX)
chmod 755 "$work"
source_dir=$PWD
metadata=$(realpath "$1")
rootfs=$(realpath "$2")
cd "$work"
# Keep the application rootfs intact. This nested VM has no render node.
mkdir -p repo/guests/immich meta/templates home
sed -e 's/intel_render = true/intel_render = false/' -e 's/"32GiB"/"4GiB"/g' \
    -e 's/"1TB"/"4GiB"/' -e 's/root_size = "4GiB"/root_size = "16GiB"/' \
    -e 's/memory = "6GiB"/memory = "4GiB"/' "$source_dir/guests/immich/deployment.nix" > repo/guests/immich/deployment.nix
git init -q repo
git -C repo add .
git -C repo -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm 'Synthetic Immich recovery'
revision=$(git -C repo rev-parse HEAD)
useradd -r -d "$work/home" immich-fixture
chown -R immich-fixture repo home
jq -n --arg checkout "$work/repo" '{repository:"synthetic/immich",checkout:$checkout,fetch_user:"immich-fixture"}' >/etc/deploy-guest.json
tar -xOf "$metadata" metadata.yaml | jq '
  .templates["/etc/systemd/system.control/immich-server.service.d/90-hostlab.conf"] = {
    when:["create"],template:"hostlab.tpl"
  }' >meta/metadata.yaml
printf '[Service]\nEnvironment=IMMICH_CONFIG_FFMPEG_ACCEL=disabled\n' >meta/templates/hostlab.tpl
printf '%s\n' "$revision" >meta/service-source-revision
tar -C meta -cJf fixture.tar.xz metadata.yaml templates service-source-revision
image=$(cat fixture.tar.xz "$rootfs" | sha256sum | cut -d' ' -f1)
locked image import "$work/fixture.tar.xz" "$rootfs" --alias "$name"
locked image set-property "$image" user.service.kind=immich "user.service.revision=$revision" user.service.repository=synthetic/immich
locked init "$image" "$name" -c user.service.project=prod -c user.service.kind=immich -c "user.service.revision=$revision" \
  -c security.guestapi=true -c security.privileged=false -c limits.cpu=4 -c limits.memory=4GiB -d root,size=16GiB
for role in persist persist-data; do
  locked storage volume create fast "$name-$role" --type filesystem zfs.block_mode=false size=4GiB
  locked config device add "$name" "$role" disk pool=fast source="$name-$role" path="/$role"
done
locked start "$name"
for _ in {1..60}; do if guest guest-state identity 2>/dev/null; then break; fi; sleep 1; done
guest guest-state prepare --initialize
guest systemctl reset-failed
guest systemctl start immich-server
waitReady() {
  for _ in {1..60}; do if guest immich-health >/dev/null 2>&1; then return; fi; sleep 2; done
  guest immich-health
}
smoke() {
  labIncus file push "$source_dir/tests/immich-smoke.sh" "$name/root/smoke.sh"
  guest bash /root/smoke.sh "$1"
}
waitReady
smoke seed
smoke verify
guest touch /root/excluded-root
guest sh -c 'find /persist-data -type f -print0 | sort -z | xargs -0 sha256sum' >media.sha256
grep -q '/encoded-video/' media.sha256
grep -q '/thumbs/' media.sha256
systemctl start "backup-guests-service@$name.service"
waitReady
"$runner" history --json | jq -e --arg name "$name" --arg image "$image" '
  map(select(.manifest.instance==$name)) | select(length==1) | .[0] |
  select(.image_retained and .manifest.root_included==false and .manifest.consistency=="clean-shutdown"
    and .manifest.original_status=="Running" and .manifest.recovery_metadata.root_image==$image
    and (.manifest.recovery_metadata.persistence_devices | keys)==["persist","persist-data"])' >point.json
archive=$(jq -er .archive point.json)
export BORG_REPO=ssh://borg@10.78.0.3/./repo
export BORG_PASSCOMMAND='cat /root/borg-passphrase'
export BORG_RSH='ssh -i /root/borg-hostlab-key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/root/borg-known-hosts'
export BORG_BASE_DIR=/var/cache/incus-backup/borg
restore=("$runner" restore prod "$name" "$archive")
"${restore[@]}" --plan
# Compare every file, including the six storage probes, before the application
# can rewrite any timestamps. This is independent of the restore CLI.
mkdir check
(
  cd check
  borg extract --sparse "$BORG_REPO::$archive" volumes/persist-data
  cd volumes
  sed 's|  /persist-data/|  persist-data/|' "$work/media.sha256" | sha256sum -c -
)
# Prove we can recover from loss of the service AND the local image.
locked stop "$name" --timeout 120
incus --force-local query "/1.0/instances/$name?project=prod" | jq -e --arg n "$name" --arg image "$image" '
  .name==$n and .status=="Stopped" and .config["volatile.base_image"]==$image and
  .devices.persist.source==($n+"-persist") and .devices["persist-data"].source==($n+"-persist-data")'
locked delete "$name"
for role in persist persist-data; do
  locked storage volume delete fast "$name-$role"
done
locked image delete "$image"
"${restore[@]}" --plan
"${restore[@]}" --yes-data-loss
[[ $(labIncus config get "$name" volatile.base_image) == "$image" ]]
[[ $(labIncus config get "$name" user.service.restored-from) == "$archive" ]]
guest bash -c 'test ! -e /root/excluded-root'
# Immich rewrites its .immich probes on each boot with epoch milliseconds.
grep -v '/\.immich$' media.sha256 >stable.sha256
labIncus file push stable.sha256 "$name/root/media.sha256"
guest sha256sum -c /root/media.sha256
# shellcheck disable=SC2016 # The directory variable is local to the guest shell.
guest bash -ec 'for dir in backups encoded-video library profile thumbs upload; do
  grep -Exq "[0-9]{13}" "/persist-data/immich/$dir/.immich"
done'
smoke verify
"$runner" history --json | jq -e --arg name "$name" '
  map(select(.manifest.instance==$name)) | length==2 and all(.[]; .image_retained)'
borg check --verify-data
echo "Immich recovered from Borg with exact image $image and both ZFS volumes"
