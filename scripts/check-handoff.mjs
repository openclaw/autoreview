import { referenceRelease } from "./reference-release.mjs";
// Compatibility oracle: the released helper owns preparation and publication.
// Swap just the response submitter and compare the two operator-visible outcomes.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const [helper, binary] = process.argv.slice(2).map((p) => resolve(p));
const python = process.env.PYTHON || "python3";
const oracle = [python, "-I", "-B", helper];
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
console.log("Guest exchange comparison with", referenceRelease(helper));
const root = mkdtempSync(join(tmpdir(), "autoreview-handoff-"));
const repo = join(root, "repo");
const env = Object.fromEntries(Object.entries(process.env).filter(([k]) =>
  ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "SYSTEMROOT"].includes(k)));
const clean = { findings: [], overall_correctness: "patch is correct",
  overall_explanation: "The supplied change was reviewed.", overall_confidence: 1, review_completion: "complete" };
const finding = { title: "Include the threshold itself", body: "A total of 100 should qualify.",
  priority: "P2", confidence: 1, category: "regression", code_location: { file_path: "shipping.js", line: 1 },
  source_attribution: null };
const incorrect = { ...clean, findings: [finding], overall_correctness: "patch is incorrect" };
const cases = [
  { name: "complete", code: 0, status: "scoped-clean", report: clean },
  { name: "filtered", code: 1, status: "filtered", report: incorrect },
  { name: "findings", code: 1, status: "findings", report: incorrect, options: ["--max-priority", "P2"] },
  { name: "incomplete", code: 2, status: "incomplete", report: { ...clean, review_completion: "incomplete" } },
  { name: "failed-final-pass", code: 1, status: "reviewer_unavailable", report: clean,
    options: ["--dataset", "examples.txt", "--max-prompt-bytes", "18000"] },
];

async function review(base, scenario, submitter, label) {
  const parent = mkdtempSync(join(root, label + "-"));
  const handoff = join(parent, "exchange");
  const reportPath = join(parent, "report.json");
  const statusPath = join(parent, "status.json");
  const child = spawn(oracle[0], [...oracle.slice(1), "--mode", "branch", "--base", base,
    "--engine", "openclaw", "--model", "fixture/reviewer", "--native-handoff", handoff,
    "--json-output", reportPath, "--status-output", statusPath, ...(scenario.options ?? [])],
    { cwd: repo, env, stdio: ["ignore", "pipe", "pipe"], timeout: 30000 });
  let diagnostic = "";
  for (const stream of [child.stdout, child.stderr]) {
    stream.on("data", (chunk) => { diagnostic = (diagnostic + chunk).slice(-4000); });
  }
  const closed = new Promise((ok, fail) => {
    child.once("error", fail);
    child.once("close", (code) => ok(code));
  });
  const prompts = [];
  try {
    for (let pass = 1; ; pass++) {
      const requestFile = join(handoff, pass + ".request.json");
      while (!existsSync(requestFile)) {
        const closedEarly = await Promise.race([closed.then(() => true), delay(25, false)]);
        assert.ok(!closedEarly, diagnostic);
      }
      const request = JSON.parse(readFileSync(requestFile));
      assert.equal(request.protocol, "autoreview-exec-v1");
      assert.equal(request.pass, pass);
      assert.equal(request.admitted_model, true);
      assert.equal(request.prompt_sha256, digest(request.prompt));
      assert.equal(request.prompt_bytes, Buffer.byteLength(request.prompt));
      prompts.push(request.prompt_sha256);
      const last = pass === request.passes;
      const failed = last && scenario.name === "failed-final-pass";
      if (failed) assert.ok(pass > 1, "scenario requires a successful earlier pass");
      const output = JSON.stringify({ ok: true, status: "ok", provider: "fixture", model: "reviewer",
        final: JSON.stringify(scenario.report) });
      const spool = join(parent, `exchange.${request.run_id}.${pass}.response.json`);
      writeFileSync(spool, JSON.stringify({ run_id: request.run_id, pass,
        prompt_sha256: request.prompt_sha256, status: failed ? "failed" : "done", output: failed ? null : output }));
      execFileSync(submitter[0], [...submitter.slice(1), "--native-submit", handoff, spool],
        { cwd: repo, env, timeout: 10000, stdio: ["ignore", "pipe", "pipe"] });
      assert.ok(!existsSync(spool));
      if (last) break;
    }
    const code = await closed;
    assert.equal(code, scenario.code, diagnostic);
    const status = JSON.parse(readFileSync(statusPath));
    assert.equal(status.status, scenario.status);
    assert.equal(status.exit_code, code);
    assert.equal(status.report_produced, existsSync(reportPath));
    assert.equal(status.report_produced, scenario.status !== "reviewer_unavailable");
    const report = existsSync(reportPath) ? JSON.parse(readFileSync(reportPath)) : null;
    assert.deepEqual(readdirSync(parent).sort(), report ? ["report.json", "status.json"] : ["status.json"]);
    return { code, prompts, status, report };
  } finally {
    if (child.exitCode === null && child.signalCode === null) child.kill();
    await closed;
  }
}

try {
  mkdirSync(repo);
  const git = (...args) => execFileSync("git", ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
    "-c", "commit.gpgSign=false", ...args], { cwd: repo, env, encoding: "utf8" }).trimEnd();
  git("init", "-q");
  writeFileSync(join(repo, "shipping.js"), "export const free = total => total >= 100;\n");
  git("add", ".");
  git("commit", "-qm", "inclusive threshold");
  const base = git("rev-parse", "HEAD");
  writeFileSync(join(repo, "shipping.js"), "export const free = total => total > 100;\n");
  git("commit", "-qam", "change threshold");
  writeFileSync(join(repo, "examples.txt"), Array.from({ length: 2000 }, (_, i) =>
    `Example ${i}: totals exactly equal to 100 qualify.\n`).join(""));
  for (const scenario of cases) {
    const legacy = await review(base, scenario, oracle, "legacy");
    const native = await review(base, scenario, [binary], "native");
    assert.deepEqual(native, legacy, scenario.name);
    console.log(`${scenario.name}: ${native.prompts.length} passes, status ${native.status.status}, exit ${native.code}`);
  }
} finally {
  rmSync(root, { recursive: true, force: true });
}
