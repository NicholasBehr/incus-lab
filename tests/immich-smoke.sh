#!/usr/bin/env bash
# Run inside a fresh, disposable Immich guest. Repeat after rebuilding its root.
set -euo pipefail
umask 077
identity=$(guest-state identity)
if ! jq -e '.project == "test"' <<< "$identity" >/dev/null; then
  # Only the nested backup lab uses a synthetic prod project. Require its
  # dedicated fixture name and the image template installed by the lab.
  jq -e '.project == "prod" and .name == "hostlab-immich"' <<< "$identity" >/dev/null
  test -f /etc/systemd/system.control/immich-server.service.d/90-hostlab.conf
fi
immich-health
guest-health --json | jq -e '
  (.status == "healthy" or .status == "degraded") and
  .checks.database == "healthy" and .checks.queue == "healthy" and
  .checks.application == "healthy" and .checks.persistence == "healthy"
' >/dev/null
accel=disabled
if test -c /dev/dri/renderD128; then
  accel=qsv
  server=$(systemctl show immich-server -p MainPID --value)
  ml=$(systemctl show immich-machine-learning -p MainPID --value)
  test -c "/proc/$server/root/dev/dri/renderD128"
  test -d "/proc/$ml/root/dev"
  test ! -e "/proc/$ml/root/dev/dri/renderD128"
elif [[ ${REQUIRE_QSV:-0} == 1 ]]; then
  echo "Quick Sync requested but the render device is absent" >&2
  exit 1
fi
echo "Testing video acceleration setting $accel"
base=http://127.0.0.1:2283/api
fixture=/persist/immich-smoke
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
request() {
  curl -fsS --max-time 30 "$@"
}
login() {
  jq '{email,password}' "$fixture/$1.json" | request --json @- "$base/auth/login" |
    jq -er '"Authorization: Bearer " + .accessToken' > "$work/$1"
}
userRequest() {
  request -H "@$work/user" "$@"
}
queues() {
  request -H "@$work/admin" "$base/queues"
}
waitForProcessing() {
  for _ in {1..90}; do
    queues > "$work/queues"
    if jq -e 'all(.[]; .statistics.failed == 0 and .statistics.waiting == 0
        and .statistics.active == 0 and .statistics.delayed == 0)' "$work/queues" >/dev/null; then
      return
    fi
    sleep 2
  done
  jq '.[] | select(.statistics.failed + .statistics.waiting + .statistics.active + .statistics.delayed > 0)' "$work/queues" >&2
  return 1
}
testOutage() {
  waitForProcessing
  "${ffmpeg[0]}" -nostdin -loglevel error -f lavfi -i testsrc2=size=960x540 -frames:v 1 "$work/outage.jpg"
  # The API must keep accepting originals while the inference service is down.
  trap 'systemctl start immich-machine-learning; rm -rf "$work"' EXIT
  systemctl stop immich-machine-learning
  local asset
  asset=$(userRequest -F "assetData=@$work/outage.jpg" -F fileCreatedAt=2026-02-01T12:00:00Z \
    -F fileModifiedAt=2026-02-01T12:00:00Z "$base/assets" | jq -er 'select(.status == "created") | .id')
  userRequest "$base/assets/$asset/original" > "$work/download"
  cmp "$work/outage.jpg" "$work/download"
  for _ in {1..30}; do
    if queues | jq -e '[.[] | select(.name == "faceDetection" or .name == "smartSearch" or .name == "ocr")
        | select(.statistics.delayed > 0)] | length == 3' >/dev/null; then
      echo "All three inference queues scheduled retries"
      systemctl start immich-machine-learning
      trap 'rm -rf "$work"' EXIT
      waitForProcessing
      userRequest --json '{"query":"colour bars"}' "$base/search/smart" |
        jq -e --arg id "$asset" 'any(.assets.items[]; .id == $id)'
      return
    fi
    sleep 1
  done
  echo "Missing inference retries" >&2
  return 1
}
upload() {
  userRequest -F "assetData=@$fixture/test.png" -F fileCreatedAt=2026-01-01T12:00:00Z \
    -F fileModifiedAt=2026-01-01T12:00:00Z "$base/assets"
}
# Leave an incomplete v4 upload for the next boot to resume.
startVideo() {
  "${ffmpeg[0]}" -nostdin -loglevel error -f lavfi -i testsrc2=size=640x480:rate=24 -t 2 \
    -c:v libx265 -preset ultrafast -x265-params pools=1:frame-threads=1:log-level=error \
    -tag:v hvc1 "$fixture/motion.mov"
  local digest
  digest=$(sha1sum "$fixture/motion.mov" | cut -c1-40 | tr a-f A-F | basenc --base16 -d | base64)
  head -c 4096 "$fixture/motion.mov" > "$work/first"
  userRequest -D "$work/headers" -H 'Content-Type: application/octet-stream' \
    -H 'X-Immich-Asset-Data: original-file-name="motion.mov", file-created-at="2026-01-01T12:00:00Z", file-modified-at="2026-01-01T12:00:00Z"' \
    -H "Repr-Digest: sha=:$digest:" -H "Upload-Length: $(stat -c %s "$fixture/motion.mov")" \
    -H 'Upload-Complete: ?0' --data-binary "@$work/first" "$base/uploads"
  tr -d '\r' < "$work/headers" | sed -nE 's|^[Ll]ocation: /api/uploads/([0-9a-f-]{36})$|\1|p' |
    tail -1 > "$fixture/motion"
  test -s "$fixture/motion"
}
verifyVideo() {
  local video offset codec resumed=false
  video=$(cat "$fixture/motion")
  if ! test -e "$fixture/linked"; then
    userRequest -I "$base/uploads/$video" > "$work/headers"
    offset=$(tr -d '\r' < "$work/headers" | sed -nE 's/^upload-offset: ([0-9]+)$/\1/ip')
    test "$offset" = 4096
    tail -c "+$((offset + 1))" "$fixture/motion.mov" > "$work/rest"
    userRequest -X PATCH -H 'Content-Type: application/partial-upload' \
      -H "Upload-Offset: $offset" -H 'Upload-Complete: ?1' --data-binary "@$work/rest" "$base/uploads/$video" |
      jq -e --arg video "$video" '.id == $video and .status == "created"'
    resumed=true
    jq -n --arg video "$video" '{livePhotoVideoId:$video}' |
      userRequest -X PATCH --json @- "$base/assets/$id" > /dev/null
  elif [[ ${REQUIRE_QSV:-0} == 1 ]] && ! test -e "$fixture/qsv-verified"; then
    echo "Cached playback cannot prove hardware encoding. Seed a fresh test guest." >&2
    return 1
  fi
  userRequest "$base/assets/$id" | jq -e --arg video "$video" '.livePhotoVideoId == $video'
  userRequest "$base/assets/$video/original" > "$work/original.mov"
  cmp "$fixture/motion.mov" "$work/original.mov"
  for _ in {1..45}; do
    userRequest "$base/assets/$video/video/playback" > "$work/playback"
    codec=$("${ffmpeg[0]%/*}/ffprobe" -v error -select_streams v:0 -show_entries stream=codec_name \
      -of default=nw=1:nk=1 "$work/playback")
    if test "$codec" = h264; then
      "${ffmpeg[0]}" -nostdin -v error -xerror -i "$work/playback" -f null -
      if [[ $accel == qsv && $resumed == true ]]; then
        journalctl -b -u immich-server --no-pager > "$work/encode.log"
        grep -Fq "Transcoding video $video with QSV-accelerated encoding and decoding" "$work/encode.log"
        grep -Fq "Successfully encoded $video" "$work/encode.log"
        if grep -Fq 'Retrying with QSV' "$work/encode.log"; then
          echo "Quick Sync fell back during transcoding" >&2
          return 1
        fi
        touch "$fixture/qsv-verified"
      fi
      touch "$fixture/linked"
      echo "Verified Live Photo pair, original HEVC bytes and H.264 playback"
      return
    fi
    sleep 2
  done
  echo "Expected H.264 transcode, found $codec" >&2
  return 1
}
ffmpeg=(/nix/store/*-jellyfin-ffmpeg-*-bin/bin/ffmpeg)
case ${1:-} in
  seed)
    request "$base/server/config" | jq -e '.isInitialized == false'
    mkdir "$fixture"
    for role in admin user; do
      jq -Rn --arg role "$role" '{email:($role+"@example.test"),name:$role,password:input}' \
        < /proc/sys/kernel/random/uuid > "$fixture/$role.json"
    done
    request --json "@$fixture/admin.json" "$base/auth/admin-sign-up" | jq -e '.isAdmin'
    login admin
    jq '. + {shouldChangePassword:false,notify:false}' "$fixture/user.json" |
      request -H "@$work/admin" --json @- "$base/admin/users" | jq -e '.isAdmin == false'
    login user
    userRequest -X PATCH --json '{"memories":{"duration":17}}' "$base/users/me/preferences" > /dev/null
    "${ffmpeg[0]}" -nostdin -loglevel error -f lavfi \
      -i testsrc=size=640x480 -frames:v 1 "$fixture/test.png"
    upload | jq -er 'select(.status == "created") | .id' > "$fixture/asset"
    jq -n --arg id "$(cat "$fixture/asset")" '{albumName:"Rotation",assetIds:[$id]}' |
      userRequest --json @- "$base/albums" | jq -er .id > "$fixture/album"
    startVideo
    ;;
  verify)
    login admin
    login user
    ;;
  outage)
    login admin
    login user
    testOutage
    exit 0
    ;;
  *) echo "Expected seed, verify or outage" >&2; exit 2 ;;
esac
request "$base/server/config" | jq -e '.isInitialized == true'
request -H "@$work/admin" "$base/admin/config" |
  jq -e --arg accel "$accel" '.job.thumbnailGeneration.concurrency == 1 and .machineLearning.enabled
    and .ffmpeg.accel == $accel
    and (.ffmpeg.accel != "qsv" or (.ffmpeg.accelDecode and .ffmpeg.preferredHwDevice == "/dev/dri/renderD128"))'
request -H "@$work/admin" "$base/admin/config/fields" |
  jq -e 'any(.[]; .key == "job.thumbnailGeneration.concurrency" and .isEditable == false)
         and any(.[]; .key == "server.loginPageMessage" and .isEditable == true)'
test "$(curl -sS --max-time 10 -o /dev/null -w '%{http_code}' -H "@$work/user" "$base/admin/users")" = 403
id=$(cat "$fixture/asset")
userRequest "$base/users/me/preferences" | jq -e '.memories.duration == 17'
if [[ $1 == verify ]]; then
  verifyVideo
  waitForProcessing
fi
upload | jq -e --arg id "$id" '.status == "duplicate" and .id == $id'
userRequest "$base/albums/$(cat "$fixture/album")" |
  jq -e --arg id "$id" '.albumName == "Rotation" and .assetCount == 1 and .albumThumbnailAssetId == $id'
userRequest "$base/assets/$id/original" > "$work/download"
cmp "$fixture/test.png" "$work/download"
for _ in {1..30}; do
  if userRequest "$base/assets/$id/thumbnail?size=preview" -o "$work/preview" && test -s "$work/preview"; then
    break
  fi
  sleep 2
done
test -s "$work/preview"
# A healthy /ping alone cannot detect a native crash on first inference.
for _ in {1..30}; do
  if curl -fsS --max-time 90 -H "@$work/user" --json '{"query":"colour bars"}' "$base/search/smart" |
      jq -e --arg id "$id" 'any(.assets.items[]; .id == $id)' >/dev/null; then
    echo "Immich $1 passed including visual and text inference"
    exit 0
  fi
  sleep 3
done
echo "Uploaded photo was not indexed for smart search" >&2
exit 1
