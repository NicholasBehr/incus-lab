#!/usr/bin/env bash
# Exercise both trust boundaries using the workflow's actual shell steps.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
sed -n '/^        id: baseline$/,/^      - name:/p' .github/workflows/ci.yml |
  sed -n '/^        run: |$/,$p' | sed '1d;$d;s/^          //' > "$work/baseline"
sed -n '/^      - name: Verify CI results$/,/^  release:$/p' .github/workflows/ci.yml |
  sed -n '/^        run: |$/,$p' | sed '1d;$d;s/^          //' > "$work/result"
cd "$work"
test -s baseline && test -s result
export GITHUB_REPOSITORY=example/repo BASE=abcdef GITHUB_OUTPUT="$work/output"
# shellcheck disable=SC2329 # used by a child bash process
gh() {
  test "$1" = api
  cat response
}
export -f gh
jq -n '{workflow_runs:[{path:".github/workflows/ci.yml",event:"push",
  head_repository:{full_name:env.GITHUB_REPOSITORY},head_branch:"main",
  head_sha:env.BASE,status:"completed",conclusion:"success"}]}' > valid
cp valid response
bash baseline >/dev/null
grep -qx verified=true output
for change in '.head_sha="different"' '.event="pull_request"' '.status="queued"' \
  '.conclusion="failure"' '.path="other"' '.head_repository.full_name="fork"' '.head_branch="feature"'; do
  jq ".workflow_runs[0] |= ($change)" valid > response
  : > output
  bash baseline >/dev/null
  grep -qx verified=false output
done
echo '{}' > response
: > output
bash baseline >/dev/null 2>&1
grep -qx verified=false output

export PLAN_RESULT=success VALIDATE_RESULT=success HAS_BUILDS=false BUILD_RESULT=skipped
export EXPECT_GATEWAY=false GATEWAY_RESULT=skipped EXPECT_PREPARE=false PREPARE_RESULT=skipped
bash result
if EXPECT_GATEWAY=true bash result >/dev/null; then exit 1; fi
if EXPECT_PREPARE=true bash result >/dev/null; then exit 1; fi
if HAS_BUILDS=true bash result >/dev/null; then exit 1; fi
export HAS_BUILDS=true BUILD_RESULT=success EXPECT_PREPARE=true PREPARE_RESULT=success
export EXPECT_GATEWAY=true GATEWAY_RESULT=success
bash result
for step in PLAN_RESULT VALIDATE_RESULT GATEWAY_RESULT PREPARE_RESULT BUILD_RESULT; do
  for status in cancelled failure skipped; do
    if env "$step=$status" bash result >/dev/null; then exit 1; fi
  done
done
echo 'PASS exact successful main baseline and required job gates'
