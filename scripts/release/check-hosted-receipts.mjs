import assert from "node:assert/strict";
import {readFileSync, readdirSync} from "node:fs";
import {basename, join} from "node:path";
import {pathToFileURL} from "node:url";
import {targets} from "./manifest.mjs";

const reviewerSteps = {
  codex: "Review with Codex",
  pi: "Review with Pi",
  claude: "Review with Claude",
  openclaw: "Review with OpenClaw",
  amp: "Review with Amp",
};
const enginesFor = (platform) => platform.startsWith("win32-")
  ? ["codex", "pi", "claude"] : Object.keys(reviewerSteps);
const matches = (actual, expected) => actual.length === expected.length &&
  actual.every((value, index) => value === expected[index]);

function jsonObject(bytes, label) {
  let value;
  try {
    value = JSON.parse(bytes);
  } catch {
    // JSON.parse can quote supplied input in an exception shown in the job log.
    throw new Error(`${label} contains malformed JSON`);
  }
  assert.ok(value && typeof value === "object" && !Array.isArray(value), `${label} must be a JSON object`);
  return value;
}

const readJson = (path) => jsonObject(readFileSync(path), basename(path));

export function parseHostedReceipt(bytes, label = "hosted receipt") {
  assert.ok(bytes.length <= 8192, `${label} exceeds the receipt size limit`);
  return jsonObject(bytes, label);
}

export function parseRunIds(input) {
  const ids = (input ?? "").split(",");
  const maximum = targets.reduce((count, [, platform]) => count + enginesFor(platform).length, 0);
  assert.ok(ids.length <= maximum && ids.every((id) => /^[1-9][0-9]{0,14}$/.test(id)) &&
    new Set(ids).size === ids.length, "supply distinct hosted qualification run IDs for publication");
  return ids;
}

export function verifyHostedRunAncestor(runHead, comparison) {
  // The workflow compares the immutable run head as BASE to the pinned main HEAD.
  assert.ok(comparison.status === "ahead" && comparison.base === runHead && comparison.merge_base === runHead,
    "hosted workflow run head does not belong to canonical main history");
}

export function selectHostedArtifact(repository, id, run, jobs, artifacts) {
  const workflow = ".github/workflows/hosted-review.yml";
  assert.ok(matches(
    [String(run.id), run.repository?.full_name, run.head_repository?.full_name, run.head_branch, run.event, run.status],
    [id, repository, repository, "main", "workflow_dispatch", "completed"],
  ) && [workflow, `${workflow}@main`].includes(run.path), `run ${id} is not completed main hosted qualification for this repository`);
  const [job] = jobs.jobs;
  assert.equal(jobs.jobs.length, 1, `run ${id} does not contain exactly one hosted job`);
  // The REST jobs request selects the attempt even when job records omit it.
  assert.ok(matches([job.name, job.run_id, job.status], ["hosted", run.id, "completed"]) &&
    (job.run_attempt === undefined || job.run_attempt === run.run_attempt),
    `run ${id} has no completed hosted job for its current attempt`);
  const [runner] = job.labels;
  const target = targets.find(([label]) => label === runner);
  assert.ok(job.labels.length === 1 && target, `run ${id} has an unexpected hosted runner`);
  const allowed = enginesFor(target[1]);
  // GitHub lists artifacts across attempts, so match the producer's attempt-qualified name.
  const names = new Map(["all", ...allowed].map((engine) => [`hosted-${runner}-${engine}-${run.run_attempt}`, engine]));
  const candidates = artifacts.artifacts.filter((artifact) => names.has(artifact.name));
  assert.equal(candidates.length, 1, `run ${id} needs exactly one hosted receipt artifact for its current attempt`);
  const [artifact] = candidates;
  assert.ok(Number.isSafeInteger(artifact.id) && artifact.id > 0 && !artifact.expired &&
    artifact.workflow_run?.id === run.id && artifact.workflow_run?.head_sha === run.head_sha &&
    artifact.size_in_bytes > 0 && artifact.size_in_bytes <= 65536 && /^sha256:[a-f0-9]{64}$/.test(artifact.digest),
    `run ${id} has an expired or invalid hosted receipt artifact`);
  const succeeded = (name) => job.steps.some((step) => step.name === name && step.conclusion === "success");
  assert.ok(succeeded("Preserve completed provider receipts"), `run ${id} did not upload receipts in its current attempt`);
  const selection = names.get(artifact.name);
  const engines = (selection === "all" ? allowed : [selection]).filter((engine) => succeeded(reviewerSteps[engine]));
  assert.ok(engines.length, `run ${id} has no successful hosted reviewer receipts`);
  return {id: artifact.id, sha256: artifact.digest.slice("sha256:".length), runner, engines};
}

export function verifyHostedReceipts(manifest, receipts) {
  const missing = new Set(targets.flatMap(([runner, platform]) =>
    enginesFor(platform).map((engine) => `${runner}/${engine}`)));
  for (const {runner, engine, receipt} of receipts) {
    const pair = `${runner}/${engine}`;
    const target = targets.find(([label]) => label === runner);
    assert.ok(target && enginesFor(target[1]).includes(engine), `unexpected hosted reviewer ${pair}`);
    const [, platform, triple] = target;
    const pkg = manifest.targets.find((entry) => entry.target === triple);
    assert.ok(pkg, `release manifest is missing ${triple}`);
    const [os, arch] = platform.split("-");
    assert.ok(matches(
      [receipt.engine, receipt.platform, receipt.arch, receipt.target, receipt.source_revision,
        receipt.executable_sha256, receipt.archive_sha256, receipt.status, receipt.location],
      [engine, os, arch, triple, manifest.source_revision, pkg.executable.sha256, pkg.archive.sha256, "findings", "discount.js:3"],
    ), `hosted receipt does not qualify this release package for ${pair}`);
    assert.ok(typeof receipt.model === "string" && receipt.model.trim(), `hosted receipt has no model for ${pair}`);
    missing.delete(pair);
  }
  assert.equal(missing.size, 0, `missing hosted reviewer receipts: ${[...missing].join(", ")}`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [mode, first, second] = process.argv.slice(2);
  if (mode === "runs") {
    console.log(parseRunIds(first).join("\n"));
  } else if (mode === "lineage") {
    verifyHostedRunAncestor(first, readJson(second));
  } else if (mode === "artifact") {
    const [run, jobs, artifacts] = ["run", "jobs", "artifacts"].map((name) => readJson(join(second, `${name}.json`)));
    console.log(JSON.stringify(selectHostedArtifact(first, basename(second), run, jobs, artifacts)));
  } else {
    assert.equal(mode, "verify");
    const receipts = readdirSync(second).flatMap((id) => {
      const dir = join(second, id);
      const {runner, engines} = readJson(join(dir, "selected.json"));
      return engines.map((engine) => {
        const bytes = readFileSync(join(dir, `${engine}.json`));
        return {runner, engine, receipt: parseHostedReceipt(bytes, `run ${id} ${engine} hosted receipt`)};
      });
    });
    verifyHostedReceipts(readJson(first), receipts);
    console.log("hosted reviewer receipts cover the signed release packages");
  }
}
