#!/usr/bin/env bash
set -euo pipefail

# Linux GNU time reports peak RSS in KiB. This gate covers one committed
# blob and its Git subprocesses. Full review planning has a separate budget.
binary="$(realpath "$1")"
fixture="$(mktemp -d)"
trap 'rm -rf -- "$fixture"' EXIT
git -C "$fixture" init --quiet
dd if=/dev/zero of="$fixture/sample" bs=1M count=128 status=none
git -C "$fixture" add -- sample
git -C "$fixture" -c user.name=Test -c user.email=test@example.invalid \
  -c commit.gpgSign=false commit --quiet -m fixture
(
  cd "$fixture"
  /usr/bin/time -f %M -o rss-kib "$binary" capture --commit HEAD --path sample > manifest.json
  node -e 'const m=require("./manifest.json"); if (m.bytes !== 128*1024*1024 || m.sha256 !== process.argv[1]) process.exit(1)' \
    "$(sha256sum sample | cut -d' ' -f1)"
  rss="$(cat rss-kib)"
  printf '128 MiB committed capture peak RSS: %s KiB\n' "$rss"
  test "$rss" -le 65536
)
