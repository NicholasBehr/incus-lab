#!/usr/bin/env bash
# Exercise the actual post-build script with an isolated GitHub double.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# This is the last step in the reusable workflow. Start at its tag assignment.
sed -n '/^          tag="guest-/,$p' .github/workflows/build-guest.yml | sed 's/^          //' >"$work/run"
cd "$work"
export GH_REPO=synthetic/fixture GUEST=test VERSION=1.0.0 GITHUB_RUN_ID=22 ARTIFACT=36
GITHUB_SHA=$(printf 'a%.0s' {1..64})
CHECKSUM=$(printf 'b%.0s' {1..64})
export GITHUB_SHA CHECKSUM
printf hello > sample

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
