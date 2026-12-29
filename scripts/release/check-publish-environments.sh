#!/usr/bin/env bash
set -euo pipefail

repo="repos/${GITHUB_REPOSITORY:?GitHub repository required}"
(( $# > 0 )) || { echo "::error::Specify a release environment to verify." >&2; exit 1; }

read_protection() {
  gh api -H "Cache-Control: no-cache" "$1" 2>/dev/null || {
    echo "::error::Cannot read release environment metadata. Confirm the environment and its protection are configured." >&2
    return 1
  }
}

for environment in "$@"; do
  endpoint="$repo/environments/$environment"
  metadata=$(read_protection "$endpoint")
  if ! jq -e --arg name "$environment" '.name == $name' <<<"$metadata" >/dev/null 2>&1; then
    echo "::error::Release environment metadata does not identify the requested environment." >&2
    exit 1
  fi
  if jq -e 'any(.protection_rules[]?; .type == "required_reviewers" and
    any(.reviewers[]?; (.reviewer.id | numbers) > 0))' <<<"$metadata" >/dev/null 2>&1; then
    continue
  fi
  # Require actual selected patterns. GitHub matches the running ref.
  if jq -e '.deployment_branch_policy.custom_branch_policies == true' <<<"$metadata" >/dev/null 2>&1; then
    policies=$(read_protection "$endpoint/deployment-branch-policies")
    if jq -e 'any(.branch_policies[]?; (.name | strings | length) > 0)' <<<"$policies" >/dev/null 2>&1; then
      continue
    fi
  fi
  apps=$(read_protection "$endpoint/deployment_protection_rules")
  if jq -e 'any(.custom_deployment_protection_rules[]?; .enabled == true and
    (.app.id | numbers) > 0)' <<<"$apps" >/dev/null 2>&1; then
    continue
  fi
  echo "::error::Release environment $environment needs a selected branch or tag pattern, required reviewers, or an enabled GitHub App protection rule." >&2
  exit 1
done
