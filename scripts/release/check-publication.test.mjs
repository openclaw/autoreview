import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const environmentChecker = fileURLToPath(new URL("./check-publish-environments.sh", import.meta.url));
const stableChecker = fileURLToPath(new URL("./check-npm-stable.mjs", import.meta.url));
const wrapper = "@openclaw/autoreview";
const version = "0.13.0";
const placeholder = "0.0.0-stage";
const fixture = JSON.stringify({
  "github-release": { protection_rules: [{ type: "required_reviewers", reviewers: [{ reviewer: { id: 1 } }] }] },
  "crates-io": { deployment_branch_policy: { custom_branch_policies: true } },
  "crates-io/deployment-branch-policies": { branch_policies: [{ name: "v*" }] },
  npm: {},
  "npm/deployment_protection_rules": { custom_deployment_protection_rules: [{ enabled: true, app: { id: 1 } }] },
  "npm-stable": { protection_rules: [{ type: "required_reviewers", reviewers: [{ reviewer: { id: 1 } }] }] },
});
const gitHub = `
gh() {
  [[ "$#" == 4 && "$1" == api && "$2" == -H && "$3" == "Cache-Control: no-cache" &&
    "$4" == repos/openclaw/autoreview/environments/* ]] || return 91
  local route=${"$"}{4#repos/openclaw/autoreview/environments/}
  printf '%s\\n' "$route" >&3
  jq -e --arg route "$route" '
    .[$route] | select(. != null) |
    if ($route | contains("/")) then . else . + {name: $route} end
  ' <<< "$ENVIRONMENT_FIXTURE" || {
    echo 'inert-private-metadata-sentinel' >&2
    return 1
  }
}
source "$@"
`;

function runEnvironments(metadata, ...names) {
  const result = spawnSync("/bin/bash", ["-c", gitHub, "fixture", environmentChecker, ...names], {
    env: { PATH: process.env.PATH, ENVIRONMENT_FIXTURE: metadata, GITHUB_REPOSITORY: "openclaw/autoreview" },
    encoding: "utf8", stdio: ["ignore", "pipe", "pipe", "pipe"],
  });
  assert.doesNotMatch(result.stdout + result.stderr, /inert-private-metadata-sentinel/);
  return result;
}

test("the shared environment check accepts the existing three protection types", () => {
  const result = runEnvironments(fixture, "github-release", "crates-io", "npm", "npm-stable");
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(result.output[3].trim().split("\n"), [
    "github-release", "crates-io", "crates-io/deployment-branch-policies",
    "npm", "npm/deployment_protection_rules", "npm-stable",
  ]);
});

test("a cached successful preflight cannot authorize a later unprotected publisher", () => {
  assert.equal(runEnvironments(fixture, "github-release", "crates-io", "npm", "npm-stable").status, 0);
  for (const name of ["github-release", "crates-io", "npm", "npm-stable"]) {
    const current = JSON.parse(fixture);
    current[name] = { deployment_branch_policy: { protected_branches: true } };
    current[name + "/deployment_protection_rules"] = { custom_deployment_protection_rules: [] };
    const result = runEnvironments(JSON.stringify(current), name);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /needs a selected branch or tag pattern/);
    assert.deepEqual(result.output[3].trim().split("\n"), [name, name + "/deployment_protection_rules"]);
  }
});

test("missing environment or policy metadata fails closed with bounded output", () => {
  for (const route of ["github-release", "crates-io/deployment-branch-policies", "npm/deployment_protection_rules"]) {
    const metadata = JSON.parse(fixture);
    delete metadata[route];
    const result = runEnvironments(JSON.stringify(metadata), route.split("/")[0]);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /Cannot read release environment metadata/);
  }
});

const stagedManifest = { name: wrapper, version: placeholder };
const packument = (tags, versions = {}) => ({
  name: wrapper,
  "dist-tags": { candidate: version, ...tags },
  versions: { [version]: { name: wrapper, version }, ...versions },
});
const registry = `
globalThis.fetch = async (url, options) => {
  if (url !== "https://registry.npmjs.org/%40openclaw%2Fautoreview" ||
      options.redirect !== "error" || options.headers.Accept !== "application/json" ||
      options.headers["Cache-Control"] !== "no-cache" || Object.keys(options.headers).length !== 2) process.exit(92);
  return new Response(process.env.NPM_FIXTURE);
};
`;

function runStable(phase, metadata) {
  return spawnSync(process.execPath, [
    "--import", "data:text/javascript," + encodeURIComponent(registry), stableChecker, phase, version,
  ], { env: { PATH: process.env.PATH, NPM_FIXTURE: JSON.stringify(metadata) }, encoding: "utf8" });
}

test("first stable accepts a candidate-only wrapper or a verified npm staging placeholder", () => {
  for (const metadata of [
    packument({}),
    packument({ latest: placeholder }, { [placeholder]: stagedManifest }),
    packument({ latest: "0.9.9" }),
    packument({ latest: version }),
  ]) {
    const result = runStable("before", metadata);
    assert.equal(result.status, 0, result.stderr);
  }
});

test("unexpected tag state and newer stable versions refuse promotion", () => {
  const cases = [
    [packument({ latest: placeholder }), /not a verified staging placeholder/],
    [packument({ latest: placeholder }, { [placeholder]: { ...stagedManifest, name: "@example/wrapper" } }),
      /not a verified staging placeholder/],
    [packument({ latest: placeholder }, { [placeholder]: { ...stagedManifest, version: "0.0.1-stage" } }),
      /not a verified staging placeholder/],
    [packument({ latest: "0.14.0" }), /newer stable wrapper already selected/],
    [packument({ latest: "0.13.1-alpha.1" }), /not a stable version/],
    [packument({ latest: null }), /not a stable version/],
    [packument({ candidate: "0.12.0" }), /does not match the verified wrapper/],
    [packument({}, { [version]: null }), /does not match the verified wrapper/],
  ];
  for (const [metadata, diagnostic] of cases) {
    const result = runStable("before", metadata);
    assert.equal(result.status, 1);
    assert.match(result.stderr, diagnostic);
  }
});

test("readback requires latest to match the exact candidate", () => {
  assert.equal(runStable("after", packument({ latest: version })).status, 0);
  for (const metadata of [packument({}), packument({ latest: "0.12.0" })]) {
    const result = runStable("after", metadata);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /latest does not match the promoted wrapper/);
  }
});
