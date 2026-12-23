#!/usr/bin/env bash
# In a Nix sandbox. Use local Git and a temporary release key. Only the
# package lookup and network download are replaced.
set -euo pipefail
fixture_root=$PWD
export fixture_root
deploy=$1
export deploy
mkdir -p source/hosts/incus-cloud/installer source/docs release
cp "$2" source/hosts/incus-cloud/prepare.sh
cp "$3" source/hosts/incus-cloud/installer/manifest.py
touch source/docs/{host-lifecycle,kafka-pilot,incus-cloud}.md
cd source
git init -q
git add .
git -c user.email=test@example.invalid -c user.name=fixture commit -qm fixture
revision=$(git rev-parse HEAD)
git update-ref refs/remotes/origin/main "$revision"
printf 'kernel' >../bzImage
printf 'initrd' >../initrd.gz
for purpose in test pilot; do
  echo "init=/fixture/init incus.release=$purpose-$revision" >../cmdline
  tar -C .. -cf ../release/installer.tar bzImage initrd.gz cmdline
  if [[ $purpose == test ]]; then
    python3 hosts/incus-cloud/installer/manifest.py --test "$revision" ../release/installer.tar >/dev/null
    if python3 hosts/incus-cloud/installer/manifest.py "$revision" ../release/installer.tar; then exit 1; fi
  fi
done
if python3 hosts/incus-cloud/installer/manifest.py "$(printf 'a%.0s' {1..40})" ../release/installer.tar; then exit 1; fi
python3 hosts/incus-cloud/installer/manifest.py "$revision" ../release/installer.tar >../release/manifest.json
ssh-keygen -q -t ed25519 -N '' -f ../signer
ssh-keygen -Y sign -f ../signer -n incus-cloud-installer-v1 ../release/manifest.json
nix() {
  [[ $1 == run && $3 == path:.#deploy && $4 == -- ]]
  shift 4
  "$deploy" "$@"
}
curl() { cat "$fixture_root/published"; }
export -f nix curl
render() { bash hosts/incus-cloud/prepare.sh "$revision" ../release ../signer.pub ../out; }
echo truncated >../published
if render || [[ -e ../out ]]; then exit 1; fi
cp ../release/installer.tar ../published
cp ../release/manifest.json.sig ../saved
echo corrupted >../release/manifest.json.sig
if render || [[ -e ../out ]]; then exit 1; fi
mv ../saved ../release/manifest.json.sig
render
grep -q "cloud-$revision/installer.tar" ../out/cloud-init.yml
if render; then exit 1; fi
