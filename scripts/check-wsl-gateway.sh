#!/usr/bin/env bash
# Setup for the workflow's freshly imported Ubuntu distro. The fixture and
# its bind mounts live on Linux storage so Windows ACLs do not stand in for POSIX permissions.
set -euo pipefail
revision=${1:?expected qualified source revision}
[[ "$revision" =~ ^[a-f0-9]{40}$ && "$(uname -r)" == *microsoft-standard-WSL2* && "$(uname -m)" == x86_64 ]]
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y --no-install-recommends ca-certificates curl docker.io git jq libatomic1 xz-utils
if ! docker info >/dev/null 2>&1; then
  dockerd --host=unix:///var/run/docker.sock > /var/log/autoreview-docker.log 2>&1 &
  for ((i=0; i<60; i++)); do
    if docker info >/dev/null 2>&1; then break; fi
    sleep 1
  done
  docker info >/dev/null || { tail -30 /var/log/autoreview-docker.log; exit 1; }
fi
image=buildpack-deps:bookworm-scm@sha256:f72a59dae9cb6862c944362ab93ec2d99cda8d2b8dbbabfb4b0b8a2ae832ebae
docker pull --platform linux/amd64 "$image"
useradd --create-home --groups docker reviewfixture
work=/home/reviewfixture/qualification
install -d -m 0755 "$work" "$work/archive" "$work/install" "$work/legacy" \
  "$work/source/extensions" "$work/source/src/agents/sandbox"
test "$(findmnt -T "$work" -n -o FSTYPE)" = ext4
cp scripts/{check-gateway-review,check-plugin-guest}.mjs "$work/"
plugin="$work/source/extensions/autoreview"
cp -R plugin-source/extensions/autoreview "$plugin"
cp plugin-source/src/agents/sandbox/process-cleanup.ts "$work/source/src/agents/sandbox/"
cp scripts/qualification-packages/package{,-lock}.json "$work/install/"
archives=(qualified/autoreview-*-linux-x64.tar.gz)
[[ ${#archives[@]} == 1 && -f "${archives[0]}" ]]
tar -xzf "${archives[0]}" -C "$work/archive"
"$work/archive/autoreview" --build-info | jq -e --arg sha "$revision" \
  '.source_revision==$sha and .os=="linux" and .arch=="x86_64"'
"$work/archive/autoreview" skill verify --dir "$work/archive/skills/autoreview"
skill="$work/archive/skills/autoreview"
tar -xf qualified/legacy-skill.tar -C "$work/legacy"
legacy="$work/legacy/skills/autoreview"
printf '%s  %s\n' d4bb9f572407ede62c0a244ca37c4f32c0be511d04741a337e06603b9f8968cb "$legacy/scripts/autoreview" | sha256sum --check --strict -
# A mismatched architecture in the receipt must stop the plugin before admission.
cp -R "$skill" "$work/wrong"
jq '.build.arch="aarch64"' "$skill/skill.json" > "$work/wrong/skill.json"
node_archive="$work/node.tar.xz"
curl --fail --silent --show-error --location https://nodejs.org/dist/v26.15.1/node-v26.15.1-linux-x64.tar.xz -o "$node_archive"
printf '%s  %s\n' 382e7f8a496c242fcfa2063d23d7904cb5b0629a6cb059e26548f047511e41ae "$node_archive" | sha256sum --check --strict -
tar -xJf "$node_archive" -C /usr/local --strip-components=1
chown -R reviewfixture:reviewfixture "$work"
as_reviewer=(runuser -u reviewfixture -- env HOME=/home/reviewfixture PATH=/usr/local/bin:/usr/bin:/bin)
"${as_reviewer[@]}" npm --prefix "$work/install" ci --ignore-scripts --no-audit --no-fund
"${as_reviewer[@]}" node "$work/check-gateway-review.mjs" "$work/install" "$plugin" "$skill" "$image"
"${as_reviewer[@]}" node "$work/check-plugin-guest.mjs" "$work/install" "$plugin/src/tool.ts" \
  "$skill" "$work/wrong" "$legacy" "$image"
