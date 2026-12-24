import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const oracleRecord = `import runpy,sys
from pathlib import Path
from contextlib import nullcontext
m=runpy.run_path(sys.argv[1])
with m['capture_storage'](Path.cwd()) if 'capture_storage' in m else nullcontext():
    b=m['local_bundle'](Path.cwd())
    assert b.paths=={'discount.js'} and len(b.mixed)==1
    r=b.mixed[0]
    assert r.base.identity=='absent'
    print(r.identity)`;

export async function qualifyUnborn({ root, home, source, runGit, review, jsonPath, oracles, requests, bind }) {
  const repo = join(root, "unborn");
  mkdirSync(repo);
  const git = (...args) => runGit("-C", repo, ...args);
  const local = ["--mode", "local"], auto = ["--mode", "auto"];
  const run = (kind, target, extra = []) => review(kind, extra, false, target, repo);
  git("init", "--template=", "-b", "main");
  const before = requests();
  const sha256Repo = join(root, "unborn-sha256");
  mkdirSync(sha256Repo);
  runGit("-C", sha256Repo, "init", "--template=", "--object-format=sha256", "-b", "main");
  writeFileSync(join(sha256Repo, "discount.js"), source.replace(">= 100", "> 100"));
  runGit("-C", sha256Repo, "add", "--", "discount.js");
  writeFileSync(join(sha256Repo, "discount.js"), source);
  const sha256 = await review("mixed-unborn", ["--dry-run"], false, auto, sha256Repo);
  assert.equal(sha256.code, 0, sha256.diagnostic);
  const empty = await run("clean", local);
  assert.notEqual(empty.code, 0);
  assert.match(empty.diagnostic, /no local changes/);
  const none = await run("clean", auto);
  assert.notEqual(none.code, 0);
  assert.match(none.diagnostic, /no review target/);
  const path = join(repo, "discount.js");
  writeFileSync(path, source);
  assert.equal((await run("clean", auto, ["--dry-run"])).code, 0);
  writeFileSync(path, source.replace(">= 100", "> 100"));
  git("add", "--", "discount.js");
  assert.equal((await run("findings", local, ["--dry-run"])).code, 0);
  writeFileSync(path, source);
  assert.notEqual((await run("clean", [...local, "--base", "HEAD"])).code, 0);
  assert.equal(requests(), before);
  const mixed = await run("mixed-unborn", auto, ["--expect-findings"]);
  assert.equal(mixed.code, 0, mixed.diagnostic);
  const report = JSON.parse(readFileSync(jsonPath));
  const finding = report.findings[0];
  assert.equal(finding.source_attribution.target, "index");
  assert.equal(finding.code_location.line, 3);
  assert.equal(finding.source_attribution.source_id, "git:" + git("rev-parse", ":discount.js").toString().trim() + ":100644");
  for (const oracle of oracles) {
    const id = execFileSync(process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
      ["-I", "-B", "-c", oracleRecord, realpathSync(oracle)], { cwd: repo, encoding: "utf8",
        env: { ...process.env, HOME: home, XDG_CONFIG_HOME: join(home, ".config"), GIT_CONFIG_GLOBAL: join(home, ".gitconfig") } }).trim();
    assert.equal(finding.source_attribution.record_id, id);
  }
  const previous = readFileSync(jsonPath);
  bind(() => git("symbolic-ref", "HEAD", "refs/heads/renamed"));
  const changed = await run("mixed-unborn-rename", local);
  assert.equal(changed.status.reason, "source_changed", changed.diagnostic);
  assert.deepEqual(readFileSync(jsonPath), previous);
  bind(() => git("commit", "-qm", "first commit during review"));
  const born = await run("mixed-unborn-first-commit", local);
  assert.equal(born.status.reason, "source_changed", born.diagnostic);
  assert.deepEqual(readFileSync(jsonPath), previous);
  git("add", "--", "discount.js");
  git("commit", "-qm", "matching base");
  const base = git("rev-parse", "HEAD").toString().trim();
  git("symbolic-ref", "HEAD", "refs/heads/new-topic");
  bind(null);
  const clean = await run("unborn-explicit-empty", [...local, "--base", base]);
  assert.equal(clean.code, 0, clean.diagnostic);
  assert.equal(clean.status.status, "scoped-clean");
  console.log(JSON.stringify({ unborn_index_finding: "discount.js:3", matching_oracles: oracles.length, unborn_ref_mutation: true, first_commit_mutation: true, explicit_empty_review: true }));
}
