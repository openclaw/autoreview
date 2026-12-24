#!/usr/bin/env bash
set -euo pipefail

distribution=$(cd "${1:?expected qualified distribution directory}" && pwd -P)
receipt="$distribution/qualification.json"
archive=$(jq -er .archive.filename "$receipt")
case "$archive" in
  */*|..|'') exit 1 ;;
esac
case "$(jq -er .platform "$receipt")" in
  linux-x64) platform=linux/amd64; machine=x86_64 ;;
  linux-arm64) platform=linux/arm64; machine=aarch64 ;;
  *) exit 1 ;;
esac
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -m 755 "$work/archive"
digest=$(jq -er .archive.sha256 "$receipt")
printf '%s  %s\n' "$digest" "$distribution/$archive" | sha256sum -c -
tar -xzf "$distribution/$archive" -C "$work/archive"
executable=$(jq -er .executable.sha256 "$receipt")
revision=$(jq -er .source_revision "$receipt")
printf '%s  %s\n' "$executable" "$work/archive/autoreview" | sha256sum -c -

# The oldest exercised guest is Debian 12. Trixie is the OpenClaw sandbox
# base. Force immediate symbol binding on the exact archive in both images.
images=(
  debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
  debian:trixie-slim@sha256:a29215f6a35e51e22adffa17f89e9d2ef06214e64a2bad10d765c46aea49f11f
)
for image in "${images[@]}"; do
  docker run --rm --platform "$platform" --network none --read-only --cap-drop ALL \
    --security-opt no-new-privileges --user 65534:65534 --env LD_BIND_NOW=1 \
    --mount "type=bind,source=$work/archive,target=/candidate,readonly" "$image" \
    /bin/sh -ec '
      test "$(uname -m)" = "$1"
      getconf GNU_LIBC_VERSION >&2
      test "$(/candidate/autoreview guest verify /candidate/skills/autoreview)" = autoreview-exec-v1
      /candidate/autoreview --build-info
    ' autoreview-abi "$machine" > "$work/build.json"
  jq -e --arg sha "$executable" --arg commit "$revision" --arg arch "$machine" \
    '.executable_sha256 == $sha and .source_revision == $commit and .arch == $arch' \
    "$work/build.json" >/dev/null
  printf 'Archive loader and guest receipt passed for %s on %s\n' "$platform" "$image"
done
