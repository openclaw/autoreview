import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const referenceBundle = `import hashlib,json,runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
with m['capture_storage'](Path.cwd()):
    b=m['branch_bundle'](Path.cwd(),'HEAD^')
    units=m['branch_batch_units'](b)
    patches=[m['materialize'](u.pop('patch')) for u in units]
    print(json.dumps({'base':b.base,'head':b.commit,'bundle_sha256':m['text_digest'](b.text),
          'units':units,'patches':patches,'header_bytes':m['utf8_size'](b.branch_header),
          'bundle_bytes':m['utf8_size'](b.text)},ensure_ascii=True))`;

export function allocationProvider(state, kind, request, good, bad, finding) {
  const messages = request.input.flatMap((item) =>
    Array.isArray(item.content) ? item.content : [],
  );
  const supplied = messages.find(
    (item) => item.type === "input_text" && item.text.includes("# Explicit review assignment"),
  );
  assert.ok(supplied, "allocated prompt must reach the installed reviewer");
  const prompt = supplied.text;
  const i = state.observed.length;
  state.observed.push(prompt);
  const assignment = state.manifest.batches[i];
  for (const [unit, patch] of state.original.units.map((u, j) => [u, state.original.patches[j]])) {
    assert.equal(
      prompt.includes(patch),
      assignment.changes.includes(unit.path),
      "wrong owner for " + unit.path,
    );
  }
  assert.ok(prompt.includes("global-evidence-in-every-pass"));
  assert.ok(
    prompt.includes(
      assignment.contexts[0] === "contract.txt"
        ? "frozen-contract-body"
        : "integration-contract-body",
    ),
  );
  assert.ok(!prompt.includes("uncommitted-context-bytes"));
  assert.ok(prompt.includes("first shared context") && prompt.includes("second shared context"));
  assert.ok(
    !prompt.includes(
      assignment.contexts[0] === "contract.txt"
        ? "integration-contract-body"
        : "frozen-contract-body",
    ),
  );
  if (i === 0) assert.ok(prompt.includes("\\ud800"), "legacy escaped obligation missing");
  else assert.ok(prompt.includes(assignment.obligations[0]), "compact obligation changed");
  if (i === 0 && kind === "allocated-context-mutation")
    writeFileSync(state.contextPath, "changed after pass one");
  if (i === 0 && kind === "allocated-mutation") {
    renameSync(state.manifestDirectory, state.manifestDirectory + "-old");
    mkdirSync(state.manifestDirectory);
    writeFileSync(state.path, state.manifestInput);
  }
  if (i === 0) return good;
  const path = kind === "allocated-outside" ? "removed.txt" : "caller.js";
  return { ...bad, findings: [{ ...finding, code_location: { file_path: path, line: 1 } }] };
}

export async function qualifyAllocation({
  root,
  runGit,
  review,
  requests,
  jsonPath,
  oracles,
  releases,
  setState,
}) {
  const repo = join(root, "allocated-review"),
    directory = join(repo, ".review"),
    path = join(directory, "batches.json");
  mkdirSync(directory, { recursive: true });
  const git = (...args) =>
    runGit("-C", repo, ...args)
      .toString("utf8")
      .trim();
  const put = (file, data) => writeFileSync(join(repo, file), data);
  git("init", "--template=", "-b", "main");
  git("config", "core.autocrlf", "false");
  for (const [file, data] of [
    [".gitignore", ".review*/\n"],
    ["owner.js", "export const value = 1;\n"],
    ["removed.txt", "retired path\n"],
    ["caller.js", "use(1);\n"],
    ["contract.txt", "frozen-contract-body\r\n"],
    ["integration.txt", "integration-contract-body\n"],
    ["global.md", "global-evidence-in-every-pass"],
    ["shared-a.txt", "first shared context"],
    ["shared-b.txt", "second shared context"],
  ])
    put(file, data);
  git("add", "-A");
  git("commit", "-qm", "base");
  put("owner.js", "export const value = 2; // 🦊\n");
  put("caller.js", "use(2);\n");
  put("plain.json.gz", "ordinary UTF-8 despite its suffix\n");
  rmSync(join(repo, "removed.txt"));
  git("add", "-A");
  git("commit", "-qm", "allocated change");
  const helper = realpathSync(oracles[releases.indexOf("v0.12.0")]);
  const original = JSON.parse(
    execFileSync(
      process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
      ["-I", "-B", "-c", referenceBundle, helper],
      { cwd: repo, encoding: "utf8" },
    ),
  );
  const contexts = ["contract.txt", "integration.txt", "shared-a.txt", "shared-b.txt"].map((p) => ({
    path: p,
    mode: "100644",
    blob: git("rev-parse", "HEAD:" + p),
  }));
  const manifest = {
    version: 1,
    base: original.base,
    head: original.head,
    bundle_sha256: original.bundle_sha256,
    contexts,
    batches: [
      {
        name: "owner",
        kind: "owner",
        changes: ["removed.txt", "owner.js", "plain.json.gz"],
        contexts: ["contract.txt", "shared-a.txt", "shared-b.txt"],
        obligations: ["preserve escaped \ud800"],
      },
      {
        name: "cross-owner",
        kind: "integration",
        changes: ["caller.js", "owner.js"],
        contexts: ["integration.txt", "shared-b.txt", "shared-a.txt"],
        obligations: ['verify 🦊\r\nquoted "caller"\n'.repeat(60)],
      },
    ],
  };
  const manifestInput = JSON.stringify(manifest);
  const state = {
    manifest,
    manifestInput,
    manifestDirectory: directory,
    contextPath: join(repo, "contract.txt"),
    path,
    original,
    observed: [],
  };
  setState(state);
  put("contract.txt", "uncommitted-context-bytes\n");
  writeFileSync(path, manifestInput);
  const target = [
    "--mode",
    "branch",
    "--base",
    "HEAD^",
    "--review-batches",
    ".review/batches.json",
    "--source-context-file",
    "global.md",
    "--max-review-passes",
    "2",
  ];
  const invoke = (kind, extra = []) => {
    state.observed = [];
    return review(kind, extra, false, target, repo);
  };
  const before = requests();
  const dry = await invoke("allocated-find", ["--dry-run"]);
  assert.equal(dry.code, 0, dry.diagnostic);
  assert.equal(requests(), before);
  const run = await invoke("allocated-find", ["--expect-findings"]);
  assert.equal(run.code, 0, run.diagnostic);
  assert.equal(state.observed.length, 2);
  assert.equal(
    run.diagnostic.match(/review plan: [^\r\n]+/)[0],
    dry.diagnostic.match(/review plan: [^\r\n]+/)[0],
  );
  let report = JSON.parse(readFileSync(jsonPath));
  assert.equal(report.review_status, "findings");
  assert.deepEqual(
    report.pass_reports.map((p) => p.label),
    ["owner", "cross-owner"],
  );
  const receipt = report.review_allocation;
  for (const key of ["base", "head", "header_bytes", "bundle_bytes", "bundle_sha256", "units"])
    assert.deepEqual(receipt[key], original[key], key);
  assert.equal(receipt.manifest_sha256, digest(manifestInput));
  for (const [i, batch] of receipt.batches.entries()) {
    assert.equal(batch.name, manifest.batches[i].name);
    assert.equal(batch.kind, manifest.batches[i].kind);
    assert.deepEqual(
      batch.changes,
      original.units.filter((u) => manifest.batches[i].changes.includes(u.path)).map((u) => u.path),
    );
    assert.deepEqual(batch.contexts, manifest.batches[i].contexts);
    assert.deepEqual(batch.obligations, manifest.batches[i].obligations);
    assert.equal(batch.review_completion, "complete");
    assert.equal(Buffer.byteLength(state.observed[i]), batch.prompt_bytes);
    assert.equal(digest(state.observed[i]), batch.prompt_sha256);
  }
  for (const [i, c] of receipt.contexts.entries()) {
    const data = runGit("-C", repo, "cat-file", "blob", contexts[i].blob);
    assert.deepEqual(c, { ...contexts[i], bytes: data.length, sha256: digest(data) });
  }
  const outside = await invoke("allocated-outside");
  assert.equal(outside.code, 2, outside.diagnostic);
  report = JSON.parse(readFileSync(jsonPath));
  assert.equal(report.review_status, "incomplete");
  assert.deepEqual(
    report.review_allocation.batches.map((b) => b.review_completion),
    ["complete", "incomplete"],
  );
  const prior = readFileSync(jsonPath);
  const changed = await invoke("allocated-mutation");
  assert.notEqual(changed.code, 0, changed.diagnostic);
  assert.equal(state.observed.length, 1);
  assert.deepEqual(readFileSync(jsonPath), prior);
  const sourceChanged = await invoke("allocated-context-mutation");
  assert.notEqual(sourceChanged.code, 0, sourceChanged.diagnostic);
  assert.equal(state.observed.length, 1);
  assert.deepEqual(readFileSync(jsonPath), prior);
  const start = requests();
  for (const [name, alter, args] of [
    [
      "coverage",
      (m) => {
        m.batches[0].changes = ["owner.js"];
      },
      [],
    ],
    [
      "integration",
      (m) => {
        m.batches[1].kind = "owner";
      },
      [],
    ],
    [
      "context",
      (m) => {
        m.contexts[0].blob = "0".repeat(40);
      },
      [],
    ],
    [
      "blank obligation",
      (m) => {
        m.batches[1].obligations = ["\u001c"];
      },
      [],
    ],
    [
      "identity",
      (m) => {
        m.bundle_sha256 = "0".repeat(64);
      },
      [],
    ],
    ["budget", () => {}, ["--max-prompt-bytes", "150"]],
    ["pass count", () => {}, ["--max-review-passes", "1"]],
    ["exclusive evidence", () => {}, ["--dataset", "global.md"]],
    ["duplicate key", () => {}, []],
  ]) {
    const m = structuredClone(manifest);
    alter(m);
    let data = JSON.stringify(m);
    if (name === "duplicate key") data = data.replace('"version":1', '"version":1,"version":1');
    writeFileSync(path, data);
    const invalid = await invoke("allocated-invalid", args);
    assert.notEqual(invalid.code, 0, name);
  }
  assert.equal(requests(), start);
  assert.deepEqual(readFileSync(jsonPath), prior);
  console.log(
    JSON.stringify({
      review_allocation: true,
      release: "v0.12.0",
      canonical_units: original.units.length,
      assigned_passes: 2,
      overlap: true,
      private_contexts: true,
      manifest_mutation_stopped_pass_two: true,
      escaped_obligations: true,
    }),
  );
}
