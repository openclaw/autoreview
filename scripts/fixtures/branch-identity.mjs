import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export async function qualifyBranchIdentity({ root, home, runGit, review, oracles, releases, requests }) {
  const oracle = oracles[releases.indexOf("v0.12.0")];
  assert.ok(oracle, "branch identity qualification requires the pinned v0.12.0 helper");
  const repo = join(root, "branch-identity");
  mkdirSync(repo);
  const git = (...args) => runGit("-C", repo, ...args).toString().trim();
  git("init", "--template=", "-b", "main");
  git("config", "core.autocrlf", "false");
  git("config", "diff.suppressBlankEmpty", "true");
  for (const path of ["old.md", "mode.js", "change.js"])
    writeFileSync(join(repo, path), "one\r\n\r\nthree ☃\r\n");
  git("add", "-A");
  git("commit", "-qm", "base");
  const base = git("rev-parse", "HEAD");
  git("branch", "allocation-base");
  rmSync(join(repo, "old.md"));
  writeFileSync(join(repo, "change.js"), "new\r\n\r\nthree ☃\r\n");
  writeFileSync(join(repo, "new file.js"), "addition without newline");
  git("add", "-A");
  git("update-index", "--chmod=+x", "mode.js");
  git("commit", "-qm", "change, add, remove and chmod");
  const head = git("rev-parse", "HEAD");
  const code = `import runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
with m['capture_storage'](Path.cwd()):
    b=m['branch_bundle'](Path.cwd(),sys.argv[2])
    print(m['text_digest'](b.text))`;
  const hashes = [];
  const initialCalls = requests();
  for (const label of ["allocation-base", base, "HEAD"]) {
    const expected = execFileSync(process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
      ["-I", "-B", "-c", code, realpathSync(oracle), label], {
        cwd: repo, encoding: "utf8", env: { ...process.env, HOME: home, USERPROFILE: home, GIT_CONFIG_GLOBAL: join(home, ".gitconfig") },
      }).trim();
    const run = await review("clean", ["--dry-run"], false, ["--mode", "branch", "--base", label], repo);
    assert.equal(run.code, 0, run.diagnostic);
    const match = run.diagnostic.match(/^bundle identity: (\{[^\n]*\})$/m);
    assert.ok(match, run.diagnostic);
    assert.deepEqual(JSON.parse(match[1]), { base: label === "HEAD" ? head : base, head, bundle_sha256: expected });
    hashes.push(expected);
  }
  assert.notEqual(hashes[0], hashes[1], "the operator's base label contributes to the manifest identity");
  assert.equal(requests(), initialCalls);
  console.log(JSON.stringify({ branch_bundle_identity: true, release: "v0.12.0", ranges: 3, provider_requests: 0 }));
}
