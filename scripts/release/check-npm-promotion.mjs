import assert from "node:assert/strict";
import childProcess from "node:child_process";
import { readFileSync } from "node:fs";
import { syncBuiltinESMExports } from "node:module";
import { basename, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const self = import.meta.url;
const wrapper = "@openclaw/autoreview";
const [dir, revision, version] = process.argv.slice(-3);
const manifest = JSON.parse(readFileSync(join(dir, "release-manifest.json"), "utf8"));
const packages = new Map([
  ...manifest.targets.map(({ platform, npm_platform }) => [wrapper + "-" + platform, npm_platform]),
  [wrapper, manifest.npm_wrapper],
]);

if (pathToFileURL(process.argv[1]).href === self) {
  const platforms = [...packages.keys()].filter((name) => name !== wrapper);
  const promote = fileURLToPath(new URL("./promote.mjs", self));
  const run = (control, channel = "npm-stage") =>
    childProcess.spawnSync(process.execPath, ["--import", self, promote, channel, dir, revision, version], {
      encoding: "utf8",
      env: {
        ...process.env,
        AUTOREVIEW_NPM_PROMOTION_CONTROL: control,
        GITHUB_TOKEN: "synthetic-github",
        NODE_AUTH_TOKEN: control === "no-token" || channel === "npm" ? "" : "synthetic-stage",
      },
    });
  for (const [control, expected] of [
    ["platforms", platforms], ["partial", platforms.slice(2)], ["wrapper", [wrapper]],
  ]) {
    const result = run(control);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, /Approve the verified npm stages with 2FA/);
    const stages = result.stdout.split("\n").filter((line) => line.startsWith("{")).map(JSON.parse);
    assert.deepEqual(stages.map((stage) => stage.name), expected);
    for (const { stageId, name, version: stagedVersion, tag, distTag, sha256 } of stages) {
      assert.equal(stageId, basename(name));
      assert.deepEqual([stagedVersion, tag, distTag, sha256], [
        version, manifest.tag, "candidate", packages.get(name).sha256,
      ]);
    }
  }
  for (const channel of ["npm", "npm-stage"]) {
    const result = run("approved", channel);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stdout.split("verified published ").length - 1, packages.size);
  }
  for (const [control, expected] of [
    ["no-token", /INITIAL_NPM_STAGE_TOKEN is required/],
    ["duplicate", /Check existing stages in npm before retrying/],
    ["unkeyed-stage", /npm stage receipt identity differs/],
    ["wrong-stage-version", /npm stage receipt identity differs/],
    ["bad-bytes", /immutable registry version differs/],
    ["stale-candidate", /candidate tag differs/],
  ]) {
    const result = run(control);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, expected);
    assert.doesNotMatch(result.stdout, /"stageId"/);
  }
  const interrupted = run("protection-lost");
  assert.equal(interrupted.status, 1, interrupted.stderr);
  assert.match(interrupted.stderr, /bash did not complete/);
  const stagedBeforeRefusal = interrupted.stdout.split("\n").filter((line) => line.startsWith("{")).map(JSON.parse);
  assert.deepEqual(stagedBeforeRefusal.map((stage) => stage.name), platforms.slice(0, 1));

  const trusted = run("trusted", "npm");
  assert.equal(trusted.status, 0, trusted.stderr);
  assert.deepEqual(trusted.stdout.trim().split("\n").map((line) => line.split("@").at(-1)),
    [...packages.keys()].map(() => version));
  console.log("npm bootstrap approved-state, stage ordering, per-write protection, OIDC route, and refusal controls passed");
} else {
  // Exercise the real promotion command and signed-manifest verifier with no registry writes.
  const control = process.env.AUTOREVIEW_NPM_PROMOTION_CONTROL;
  const approved = new Set(control === "wrapper" ? [...packages.keys()].filter((name) => name !== wrapper)
    : control === "partial" ? [...packages.keys()].slice(0, 2)
    : ["approved", "bad-bytes", "stale-candidate"].includes(control) ? packages.keys() : []);
  globalThis.fetch = async (value) => {
    const { origin, pathname } = new URL(value);
    if (origin === "https://api.github.com") {
      assert.equal(pathname, "/repos/openclaw/autoreview/git/ref/tags/" + manifest.tag);
      return Response.json({ object: { type: "tag", sha: manifest.git_tag_object } });
    }
    assert.equal(origin, "https://registry.npmjs.org");
    const [, encodedName, suffix] = pathname.split("/");
    const name = decodeURIComponent(encodedName);
    assert.ok(packages.has(name), "unexpected package " + name);
    if (!approved.has(name)) return new Response(null, { status: 404 });
    if (suffix === "bytes") {
      return new Response(control === "bad-bytes" ? "different" : readFileSync(join(dir, packages.get(name).filename)));
    }
    if (suffix === version) return Response.json({ name, version, dist: { tarball: origin + "/" + encodedName + "/bytes" } });
    assert.equal(suffix, undefined);
    return Response.json({ "dist-tags": { candidate: control === "stale-candidate" ? "0.0.0-old" : version } });
  };
  let protectionChecked = false;
  let checks = 0;
  childProcess.spawnSync = (command, args, options) => {
    if (command === "bash") {
      assert.equal(basename(args[0]), "check-publish-environments.sh");
      assert.deepEqual(args.slice(1), ["npm"]);
      assert.deepEqual(options.env, {
        PATH: process.env.PATH, GITHUB_REPOSITORY: "openclaw/autoreview", GH_TOKEN: "synthetic-github",
      });
      assert.equal(protectionChecked, false, "each write needs its own protection check");
      checks++;
      if (control === "protection-lost" && checks === 2) return { status: 1 };
      protectionChecked = true;
      return { status: 0 };
    }
    assert.equal(command, "npm");
    assert.equal(protectionChecked, true, "npm was reached before checking current protection");
    protectionChecked = false;
    const i = args.indexOf("publish");
    const record = [...packages].find(([, entry]) => join(dir, entry.filename) === args[i + 1]);
    assert.ok(record, "npm did not receive the original signed tarball");
    const [name] = record;
    const flags = ["--access", "public", "--tag", "candidate", "--provenance",
      "--registry=https://registry.npmjs.org/"];
    if (control === "trusted") {
      assert.equal(i, 0);
      assert.equal(process.env.NODE_AUTH_TOKEN, "");
      assert.deepEqual(args.slice(i + 2), flags);
      assert.equal(name, [...packages.keys()][approved.size]);
      approved.add(name);
      return { status: 0 };
    }
    assert.ok(["platforms", "partial", "wrapper", "duplicate", "unkeyed-stage", "wrong-stage-version", "protection-lost"].includes(control),
      "unexpected npm write");
    assert.equal(i, 1);
    assert.equal(args[0], "stage");
    assert.equal(process.env.NODE_AUTH_TOKEN, "synthetic-stage");
    assert.deepEqual(args.slice(i + 2), [...flags, "--json"]);
    assert.equal(name === wrapper, control === "wrapper");
    if (control === "duplicate") return { status: 1 };
    const receipt = { name, version: control === "wrong-stage-version" ? "0.0.0-other" : version, stageId: basename(name) };
    return { status: 0, stdout: JSON.stringify(control === "unkeyed-stage" ? receipt : { [name]: receipt }) };
  };
  syncBuiltinESMExports();
}
