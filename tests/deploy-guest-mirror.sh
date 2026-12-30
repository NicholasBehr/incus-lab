#!/usr/bin/env bash
# Exercise the actual post-build script with an isolated GitHub double.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# This is the last step in the reusable workflow. Start at its tag assignment.
sed -n '/^          tag="guest-/,$p' .github/workflows/build-guest.yml | sed 's/^          //' >"$work/run"
sed -n '/^          mkdir "[$]RUNNER_TEMP\/receipt"/,/^      - uses:/p' .github/workflows/prepare-guest.yml |
  sed '$d;s/^          //' >"$work/receipt.sh"
sed -n '/^          cd "[$]RUNNER_TEMP\/receipt"/,/^      - name:/p' .github/workflows/build-guest.yml |
  sed '$d;s/^          //' >"$work/verify.sh"
cd "$work"
export GH_REPO=synthetic/fixture GUEST=test VERSION=1.0.0 GITHUB_RUN_ID=22 ARTIFACT=36
GITHUB_SHA=$(printf 'a%.0s' {1..64})
printf hello > sample
mkdir guest
sha256sum sample > guest/SHA256SUMS
CHECKSUM=$(sha256sum guest/SHA256SUMS | cut -d' ' -f1)
DIGEST=$(sha256sum sample | cut -d' ' -f1)
export GITHUB_SHA CHECKSUM DIGEST RUNNER_TEMP="$work" GITHUB_OUTPUT="$work/outputs"

# Verify a prepared guest including a failed-jobs-only retry, then challenge
# each part of the cross-job binding before any signing action can run.
bash -euo pipefail receipt.sh
# shellcheck disable=SC2329 # exported for verify.sh
gh() {
  test "$1 $2" = "api repos/$GH_REPO/actions/artifacts/$ARTIFACT"
  cat "$RUNNER_TEMP/archive.json"
}
export -f gh
jq -n '{id:36, name:"test-1.0.0-aaaaaaaa-attested", expired:false,
  digest:("sha256:" + env.DIGEST),
  workflow_run:{id:22, head_sha:env.GITHUB_SHA, head_branch:"main"}}' > good.json
cp good.json archive.json
GITHUB_RUN_ATTEMPT=2 bash -euo pipefail verify.sh
printf 'artifact=%s\nversion=%s\nchecksum=%s\n' "$ARTIFACT" "$VERSION" "$CHECKSUM" | cmp - "$GITHUB_OUTPUT"
for change in '.id=37' '.name="wrong"' '.expired=true' '.digest="other"' \
  '.workflow_run.id=23' '.workflow_run.head_sha="old"' '.workflow_run.head_branch="other"'; do
  jq "$change" good.json > archive.json
  if bash -euo pipefail verify.sh; then exit 1; fi
done
cp good.json archive.json
echo tampered >> receipt/SHA256SUMS
if bash -euo pipefail verify.sh; then exit 1; fi
echo 'PASS guest acceptance, retry and artifact identity checks'

# No network, token, or checkout used in the publishing job.
gh() {
  case "$1 $2" in
    "release view") test -f existing.json && cat existing.json ;;
    "release create")
      test "$3" = guest-test-1.0.0
      test ! -e existing.json
      cmp sample guest.zip.0000
      jq -n --rawfile body manifest --arg targetCommitish "$GITHUB_SHA" \
        '{body:$body,targetCommitish:$targetCommitish,isDraft:false}' > existing.json
      ;;
    api*zip) cat sample ;;
    api*) printf 'sha256:%s\n' "$(sha256sum sample | cut -d' ' -f1)" ;;
    *) exit 9 ;;
  esac
}
export -f gh
bash -euo pipefail run
jq -e '.run_id == 22 and .artifact_id == 36 and .size == 5 and .revision == env.GITHUB_SHA and .checksums == env.CHECKSUM' manifest
bash -euo pipefail run
if CHECKSUM=changed bash -euo pipefail run; then exit 1; fi
jq '.isDraft=true' existing.json > draft
mv draft existing.json
if bash -euo pipefail run; then exit 1; fi
echo 'PASS guest release publication, retry, collision and incomplete draft'
