#!/usr/bin/env bash
# Test the exact notification command with a temporary producer double.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
! grep -qE 'KAFKA_(CREDENTIAL|USERNAME|PASSWORD|BOOTSTRAP_SERVERS)' .github/workflows/notify.yml || exit 1
sed -n '/^          for wait/,$p' .github/workflows/notify.yml | sed 's/^          //' > "$work/notify"
test -s "$work/notify"
cd "$work"
mkdir -p result/bin
cat > result/bin/events <<'PRODUCER'
#!/usr/bin/env bash
set -eu
test "$#" -eq 4
test "$1" = release-publish
test "$2" = synthetic/fixture
test "$3" = "$REVISION"
test "$4" = 88
test -z "${KAFKA_USERNAME:-}${KAFKA_PASSWORD:-}${KAFKA_CREDENTIAL:-}"
echo sent >>calls
test "$(wc -l <calls)" -ge 2
PRODUCER
chmod +x result/bin/events
export GITHUB_REPOSITORY=synthetic/fixture RUN_ID=88
REVISION=$(printf 'a%.0s' {1..64})
export REVISION
bash -euo pipefail notify >/dev/null
test "$(wc -l <calls)" -eq 2
echo 'PASS notification without static secrets and retry'
