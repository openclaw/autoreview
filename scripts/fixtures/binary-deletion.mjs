import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export function inspectDeletedBinary(input, identities, forcedOnly) {
  for (const [path, oid] of identities) {
    assert.ok(input.includes(path) && input.includes(oid) && input.includes("mode 100644"));
  }
  if (!forcedOnly) assert.ok(input.includes("-visible-deleted-text"));
  assert.ok(!input.includes("former-content-marker"));
  assert.ok(!input.includes("working-copy-marker"));
}

export async function qualifyDeletedBinary({
  root,
  home,
  runGit,
  review,
  oracles,
  releases,
  requests,
  bind,
}) {
  const repo = join(root, "binary-deletion");
  mkdirSync(repo);
  const git = (...args) =>
    runGit("-C", repo, ...args)
      .toString()
      .trim();
  git("init", "--template=", "-b", "main");
  git("config", "core.autocrlf", "false");
  const discount = "function discount(total) {\n  // inclusive\n  return total >= 100;\n}\n";
  const write = (path, bytes) => writeFileSync(join(repo, path), bytes);
  write("discount.js", discount);
  write("notes.md", "visible-deleted-text\n");
  write("former.png", Buffer.from("\0former-content-marker"));
  write(
    "forced.dat",
    Buffer.concat([Buffer.alloc(70000, 32), Buffer.from("\0former-content-marker")]),
  );
  write(".gitattributes", "forced.dat diff\n");
  git("add", "-A");
  git("commit", "-qm", "establish previous binary versions");
  const base = git("rev-parse", "HEAD");
  const ids = ["former.png", "forced.dat"].map((path) => [path, git("rev-parse", "HEAD:" + path)]);
  rmSync(join(repo, "former.png"));
  rmSync(join(repo, "notes.md"));
  write("discount.js", discount.replace(">= 100", "> 100"));
  git("add", "-A");
  git("commit", "-qm", "delete binary with ordinary regression");
  const commit = ["--mode", "commit", "--commit", "HEAD"];
  const branch = ["--mode", "branch", "--base", base];
  const oracle = realpathSync(oracles[releases.indexOf("v0.12.0")]);
  const reference = (mode, paths) => {
    const code = `import hashlib,json,runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
with m['capture_storage'](Path.cwd()):
    bundle=m[sys.argv[2]+'_bundle'](Path.cwd(),sys.argv[3])
    content=m['materialize'](bundle.text)
    print(json.dumps([sorted(bundle.paths),len(bundle.images),'former-content-marker' in content,hashlib.sha256(content.encode()).hexdigest()]))`;
    const result = execFileSync(
      process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
      ["-I", "-B", "-c", code, oracle, mode, mode === "commit" ? "HEAD" : base],
      { cwd: repo, encoding: "utf8", env: { ...process.env, HOME: home, USERPROFILE: home } },
    );
    const [visible, images, leaked, hash] = JSON.parse(result);
    assert.deepEqual([visible, images, leaked], [paths.sort(), 0, false]);
    return hash;
  };
  const firstPaths = ["discount.js", "former.png", "notes.md"];
  reference("commit", firstPaths);
  const releasedDigest = reference("branch", firstPaths);
  write(".gitattributes", "notes.md -diff\nformer.png diff\nforced.dat -diff\n");
  git("add", "--", ".gitattributes");
  const dry = await review("binary-deletion", ["--dry-run"], false, branch, repo);
  assert.equal(dry.code, 0, dry.diagnostic);
  const identity = dry.diagnostic.match(/bundle identity: (\{[^\n]*\})/);
  assert.ok(identity, dry.diagnostic);
  assert.equal(JSON.parse(identity[1]).bundle_sha256, releasedDigest);
  bind(ids.slice(0, 1));
  const result = await review("binary-deletion", ["--expect-findings"], false, commit, repo);
  assert.equal(result.code, 0, result.diagnostic);
  git("restore", "--staged", "--worktree", "--", ".gitattributes");
  rmSync(join(repo, "forced.dat"));
  git("add", "-A");
  git("commit", "-qm", "delete an attribute-forced text file with a late NUL");
  bind(ids.slice(1));
  const forced = await review("binary-forced-commit", [], false, commit, repo);
  assert.equal(forced.code, 0, forced.diagnostic);
  write("former.png", "working-copy-marker");
  reference("branch", ["discount.js", "former.png", "forced.dat", "notes.md"]);
  bind(ids);
  const projected = await review("binary-deletion", ["--expect-findings"], false, branch, repo);
  assert.equal(projected.code, 0, projected.diagnostic);
  write("addition.bin", Buffer.from([17, 0, 88]));
  git("add", "--", "addition.bin");
  git("commit", "-qm", "include a changed binary beside both deletions");
  const prior = requests();
  assert.notEqual((await review("binary-deletion", [], false, branch, repo)).code, 0);
  assert.equal(requests(), prior);
  console.log(
    JSON.stringify({
      binary_deletion: true,
      scopes: ["commit", "branch"],
      forced_text_late_nul: true,
    }),
  );
}
