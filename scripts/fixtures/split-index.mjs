import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, realpathSync, renameSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

export async function qualifySplitIndex({ root, home, runGit, review, jsonPath, requests, oracles, releases }) {
  const oracle = realpathSync(oracles[releases.indexOf("v0.12.0")]);
  const source = "export function discounted(total) {\n  // Include exactly 100.\n  return total >= 100;\n}\n";
  const inspect = `import json,runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
with m["capture_storage"](Path.cwd()):
    b=m["local_bundle"](Path.cwd())
    print(json.dumps({"paths":sorted(b.paths),"mixed":b.mixed[0].identity}))`;
  for (const objectFormat of ["sha1", "sha256"]) {
    const owner = join(root, "split-" + objectFormat);
    const linked = join(root, "linked-" + objectFormat);
    mkdirSync(owner);
    const git = (dir, ...args) => runGit("-C", dir, ...args).toString().trim();
    git(owner, "init", "--template=", "-b", "main", "--object-format=" + objectFormat);
    writeFileSync(join(owner, "discount.js"), source);
    writeFileSync(join(owner, "remove.txt"), "remove this line\n");
    git(owner, "add", ".");
    git(owner, "commit", "-qm", "establish discount policy");
    git(owner, "worktree", "add", "--quiet", "-b", "linked", linked);
    for (const repo of [owner, linked]) {
      git(repo, "config", "splitIndex.maxPercentChange", "100");
      git(repo, "update-index", "--index-version", repo === owner ? "2" : "4");
      git(repo, "update-index", "--split-index");
      writeFileSync(join(repo, "discount.js"), source.replace(">= 100", "> 100"));
      writeFileSync(join(repo, "added.txt"), "additional staged text\n");
      git(repo, "add", "--", "discount.js", "added.txt");
      git(repo, "rm", "-q", "--", "remove.txt");
      writeFileSync(join(repo, "discount.js"), source);
      const index = git(repo, "rev-parse", "--path-format=absolute", "--git-path", "index");
      const base = git(repo, "rev-parse", "--path-format=absolute", "--shared-index-path");
      assert.equal(dirname(base), dirname(index));
      const overlay = readFileSync(index), shared = readFileSync(base);
      const ref = JSON.parse(execFileSync(process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
        ["-I", "-B", "-c", inspect, oracle], { cwd: repo, env: { ...process.env, HOME: home, USERPROFILE: home } }));
      assert.deepEqual(ref.paths, ["added.txt", "discount.js", "remove.txt"]);
      const before = requests();
      const originalTime = statSync(base, { bigint: true }).mtimeNs;
      const run = await review("mixed-split", ["--expect-findings"], false, ["--mode", "auto"], repo);
      assert.equal(run.code, 0, run.diagnostic);
      assert.equal(run.status.status, "findings");
      assert.equal(requests(), before + 1);
      const report = readFileSync(jsonPath);
      const finding = JSON.parse(report).findings[0];
      assert.equal(finding.code_location.line, 3);
      assert.equal(finding.source_attribution.target, "index");
      assert.equal(finding.source_attribution.record_id, ref.mixed);
      assert.deepEqual(readFileSync(index), overlay);
      assert.deepEqual(readFileSync(base), shared);
      assert.equal(statSync(base, { bigint: true }).mtimeNs, originalTime, "review refreshed the live shared index");
      const refused = async () => {
        const run = await review("split-incomplete", [], false, ["--mode", "local"], repo);
        assert.notEqual(run.code, 0);
        assert.equal(requests(), before + 1);
        assert.deepEqual(readFileSync(jsonPath), report);
      };
      renameSync(base, base + ".parked");
      try { await refused(); } finally { renameSync(base + ".parked", base); }
      const changed = Buffer.from(shared);
      changed[changed.length - (objectFormat === "sha1" ? 20 : 32) - 1] ^= 1;
      writeFileSync(base, changed);
      try { await refused(); } finally { writeFileSync(base, shared); }
      // The index format permits a link with a null object ID. Its entries
      // are self-contained, and no sharedindex.000… file should be opened.
      git(repo, "update-index", "--no-split-index");
      const hashLength = objectFormat === "sha1" ? 20 : 32;
      const plain = readFileSync(index).subarray(0, -hashLength);
      const link = Buffer.alloc(8 + hashLength);
      link.write("link"); link.writeUInt32BE(hashLength, 4);
      const content = Buffer.concat([plain, link]);
      writeFileSync(index, Buffer.concat([content, createHash(objectFormat).update(content).digest()]));
      assert.match(git(repo, "ls-files", "--stage"), /discount\.js/);
      const zero = await review("split-zero", ["--dry-run"], false, ["--mode", "local"], repo);
      assert.equal(zero.code, 0, zero.diagnostic);
      assert.equal(requests(), before + 1);
    }
  }
  console.log(JSON.stringify({ split_index: true, layouts: ["primary", "linked"], formats: ["sha1", "sha256"], staged_finding: "discount.js:3", oracle: "v0.12.0" }));
}
