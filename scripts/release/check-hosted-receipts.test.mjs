import assert from "node:assert/strict";
import test from "node:test";
import {parseHostedReceipt, parseRunIds, selectHostedArtifact, verifyHostedReceipts, verifyHostedRunAncestor} from "./check-hosted-receipts.mjs";
import {targets} from "./manifest.mjs";

const repository = "openclaw/autoreview";
const source = "a".repeat(40);
const executable = "b".repeat(64);
const archive = "c".repeat(64);
const manifest = {
  source_revision: source,
  targets: targets.map(([, , target], index) => ({target,
    executable: {sha256: executable.slice(1) + index}, archive: {sha256: archive.slice(1) + index}})),
};

function hostedRun() {
  const run = {
    id: 123, repository: {full_name: repository}, head_repository: {full_name: repository},
    head_branch: "main", head_sha: source, path: ".github/workflows/hosted-review.yml",
    event: "workflow_dispatch", status: "completed", conclusion: "failure", run_attempt: 2,
  };
  const upload = {name: "Preserve completed provider receipts", conclusion: "success"};
  const jobs = {jobs: [{name: "hosted", run_id: run.id, run_attempt: 2, status: "completed", labels: ["windows-2022"],
    steps: [{name: "Review with Codex", conclusion: "success"}, {name: "Review with Pi", conclusion: "failure"}, upload]}]};
  const artifacts = {artifacts: [{id: 456, name: "hosted-windows-2022-all-2", expired: false, size_in_bytes: 154,
    digest: `sha256:${archive}`, workflow_run: {id: run.id, head_sha: source}}]};
  return [run, jobs, artifacts];
}

const coverage = targets.flatMap(([runner, platform, target], index) => {
  const [os, arch] = platform.split("-");
  const engines = os === "win32" ? ["codex", "pi", "claude"] : ["codex", "pi", "claude", "openclaw", "amp"];
  return engines.map((engine) => ({runner, engine, receipt: {
    engine, model: "selected-model", platform: os, arch, target, source_revision: source,
    executable_sha256: manifest.targets[index].executable.sha256, archive_sha256: manifest.targets[index].archive.sha256,
    status: "findings", location: "discount.js:3",
  }}));
});

test("release dispatch accepts bounded, distinct run IDs only", () => {
  assert.deepEqual(parseRunIds("123,456"), ["123", "456"]);
  for (const invalid of ["", "123,123", " 123", "01", "9".repeat(16), "123/attempts", Array.from({length: 27}, (_, n) => n + 1).join(",")]) {
    assert.throws(() => parseRunIds(invalid), /distinct hosted qualification run IDs/);
  }
});

test("partial hosted runs preserve successful engines, including on Windows", () => {
  assert.deepEqual(selectHostedArtifact(repository, "123", ...hostedRun()),
    {id: 456, sha256: archive, runner: "windows-2022", engines: ["codex"]});
});

test("an older hosted producer must be an ancestor of the pinned main commit", () => {
  const olderMain = "b".repeat(40);
  const otherLineage = "c".repeat(40);
  const comparison = {status: "ahead", base: olderMain, merge_base: olderMain};
  assert.doesNotThrow(() => verifyHostedRunAncestor(olderMain, comparison));
  for (const altered of [{status: "diverged"}, {status: "behind"}, {base: otherLineage}, {merge_base: otherLineage}]) {
    assert.throws(() => verifyHostedRunAncestor(olderMain, {...comparison, ...altered}), /canonical main history/);
  }
});

test("ref-qualified main runs select only the current attempt artifact", () => {
  const evidence = hostedRun();
  const [run, , artifacts] = evidence;
  run.path += "@main";
  const [current] = artifacts.artifacts;
  const prior = {...current, id: 455, name: "hosted-windows-2022-all-1"};
  artifacts.artifacts.unshift(prior);
  assert.equal(selectHostedArtifact(repository, "123", ...evidence).id, current.id);
  artifacts.artifacts = [prior];
  assert.throws(() => selectHostedArtifact(repository, "123", ...evidence), /artifact for its current attempt/);
});

test("attempt-scoped jobs may omit the duplicated attempt field", () => {
  const evidence = hostedRun();
  const [, jobs] = evidence;
  delete jobs.jobs[0].run_attempt;
  assert.equal(selectHostedArtifact(repository, "123", ...evidence).id, 456);
  jobs.jobs[0].run_attempt = 1;
  assert.throws(() => selectHostedArtifact(repository, "123", ...evidence), /no completed hosted job for its current attempt/);
});

test("only a completed first-party workflow and its current successful upload can supply receipts", () => {
  for (const [change, message] of [
    [([run]) => { run.head_repository.full_name = "other/autoreview"; }, /completed main hosted qualification/],
    [([run]) => { run.path = ".github/workflows/ci.yml"; }, /completed main hosted qualification/],
    [([run]) => { run.path += "@topic"; }, /completed main hosted qualification/],
    [([run]) => { run.status = "in_progress"; }, /completed main hosted qualification/],
    [([, jobs]) => { jobs.jobs[0].steps.at(-1).conclusion = "failure"; }, /did not upload receipts/],
    [([, , artifacts]) => { artifacts.artifacts[0].expired = true; }, /expired or invalid/],
    [([, , artifacts]) => { artifacts.artifacts[0].workflow_run.id = 456; }, /expired or invalid/],
  ]) {
    const evidence = hostedRun();
    change(evidence);
    assert.throws(() => selectHostedArtifact(repository, "123", ...evidence), message);
  }
});

test("malformed or mismatched receipt data stays out of diagnostics", () => {
  const fixtureValue = "SYNTHETIC_PRIVATE_RECEIPT_VALUE";
  const [first] = coverage;
  const receipt = {...first.receipt, source_revision: `${fixtureValue}\nsecond line`};
  function safeError(expression, message) {
    assert.throws(expression, (error) => {
      assert.equal(error.message, message);
      assert.doesNotMatch(error.stack, new RegExp(fixtureValue));
      return true;
    });
  }
  safeError(() => parseHostedReceipt(Buffer.from(fixtureValue)), "hosted receipt contains malformed JSON");
  safeError(() => parseHostedReceipt(Buffer.from(JSON.stringify([fixtureValue]))), "hosted receipt must be a JSON object");
  safeError(() => parseHostedReceipt(Buffer.from(fixtureValue.repeat(1024))), "hosted receipt exceeds the receipt size limit");
  safeError(() => verifyHostedReceipts(manifest, [{...first, receipt}]),
    "hosted receipt does not qualify this release package for macos-15/codex");
});

test("all 26 advertised engine and target pairs qualify, and duplicate receipts cannot cover a gap", () => {
  assert.equal(coverage.length, 26);
  assert.doesNotThrow(() => verifyHostedReceipts(manifest, [...coverage, coverage[0]]));
  assert.throws(() => verifyHostedReceipts(manifest, [...coverage.slice(1), coverage[1]]), /missing hosted reviewer receipts: macos-15\/codex/);
  const windows = coverage.find(({runner}) => runner === "windows-2022");
  assert.throws(() => verifyHostedReceipts(manifest, [...coverage, {...windows, engine: "amp"}]), /unexpected hosted reviewer windows-2022\/amp/);
});

test("a receipt must match its source, package, executable, runner, engine and observed result", () => {
  const [first, ...rest] = coverage;
  for (const [field, value] of Object.entries({source_revision: "d".repeat(40), executable_sha256: archive,
    archive_sha256: executable, target: "x86_64-apple-darwin", platform: "linux", arch: "x64",
    engine: "pi", status: "clean", location: "discount.js:4"})) {
    const receipt = {...first.receipt, [field]: value};
    assert.throws(() => verifyHostedReceipts(manifest, [{...first, receipt}, ...rest]), /does not qualify this release package/);
  }
  assert.throws(() => verifyHostedReceipts(manifest, [{...first, receipt: {...first.receipt, model: " "}}, ...rest]), /no model/);
});
