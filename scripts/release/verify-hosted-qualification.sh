#!/usr/bin/env bash
set -euo pipefail

manifest=${1:?release manifest required}
evidence=$(mktemp -d)
trap 'rm -r -- "$evidence"' EXIT
checker=scripts/release/check-hosted-receipts.mjs
run_ids=$(node "$checker" runs "${HOSTED_RUNS-}")
repo="repos/$GITHUB_REPOSITORY"
api="$repo/actions"
runs="$evidence/runs"
verified_heads="$evidence/main-lineage"
mkdir "$runs" "$verified_heads"

# A dispatch can target a tag. Pin the canonical branch before processing any runs.
main_sha=$(gh api "$repo/git/ref/heads/main" --jq 'select(.ref=="refs/heads/main" and .object.type=="commit") | .object.sha')
if [[ ! "$main_sha" =~ ^[a-f0-9]{40}$ ]]; then
  echo "could not resolve canonical main for hosted qualification" >&2
  exit 1
fi
: > "$verified_heads/$main_sha"

# GitHub I/O stays in the workflow. The receipt verifier only reads local data.
while IFS= read -r id; do
  dir="$runs/$id"
  mkdir "$dir"
  gh api "$api/runs/$id" > "$dir/run.json"
  attempt=$(jq -er '.run_attempt | select(type=="number" and .>=1 and .==floor)' "$dir/run.json")
  gh api "$api/runs/$id/attempts/$attempt/jobs" > "$dir/jobs.json"
  gh api "$api/runs/$id/artifacts?per_page=100" > "$dir/artifacts.json"
  node "$checker" artifact "$GITHUB_REPOSITORY" "$dir" > "$dir/selected.json"
  head_sha=$(jq -er '.head_sha | select(type=="string" and test("^[a-f0-9]{40}$"))' "$dir/run.json")
  if [[ ! -f "$verified_heads/$head_sha" ]]; then
    gh api "$repo/compare/$head_sha...$main_sha?per_page=1" \
      --jq '{status,base:.base_commit.sha,merge_base:.merge_base_commit.sha}' > "$dir/lineage.json"
    node "$checker" lineage "$head_sha" "$dir/lineage.json"
    : > "$verified_heads/$head_sha"
  fi
  artifact_id=$(jq -er '.id' "$dir/selected.json")
  digest=$(jq -er '.sha256' "$dir/selected.json")
  gh api "$api/artifacts/$artifact_id/zip" > "$dir/receipts.zip"
  actual=$(sha256sum < "$dir/receipts.zip" | cut -d ' ' -f 1)
  if [[ "$actual" != "$digest" ]]; then
    echo "hosted receipt artifact $artifact_id digest mismatch" >&2
    exit 1
  fi
  engines=$(jq -er '.engines[]' "$dir/selected.json")
  while IFS= read -r engine; do
    if ! unzip -p "$dir/receipts.zip" "$engine.json" 2>/dev/null | head -c 8193 > "$dir/$engine.json"; then
      echo "hosted receipt artifact $artifact_id could not extract the $engine receipt" >&2
      exit 1
    fi
  done <<< "$engines"
done <<< "$run_ids"

node "$checker" verify "$manifest" "$runs"
