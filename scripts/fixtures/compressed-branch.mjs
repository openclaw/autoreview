import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { gzipSync } from "node:zlib";

const digest = (data) => createHash("sha256").update(data).digest("hex");
const probe = `import runpy,sys
from pathlib import Path
from contextlib import nullcontext
m=runpy.run_path(sys.argv[1])
with m['capture_storage'](Path.cwd()) if 'capture_storage' in m else nullcontext():
    b=m['branch_bundle'](Path.cwd(),sys.argv[2])
    text=m['materialize'](b.text) if 'materialize' in m else b.text
    print('\\n'.join(l for l in text.splitlines() if l.startswith('compressed-')))`;

export async function qualifyCompressed({
  repo,
  runGit,
  review,
  jsonPath,
  oracles,
  releases,
  requests,
  bind,
}) {
  for (const format of ["sql", "json"]) {
    const name = "threshold." + format + ".gz",
      path = join(repo, name);
    const oldText = "fixture\namount\nthreshold = 100\n" + "old row for each order\n".repeat(65);
    const newText = oldText.replace("100", "101").replaceAll("old row", "new row");
    const provenance = [];
    let base;
    for (const [side, content] of [
      ["before", oldText],
      ["after", newText],
    ]) {
      const encoded = gzipSync(content);
      writeFileSync(path, encoded);
      runGit("add", "--", name);
      runGit("commit", "-qm", side + " archive");
      if (side === "before") base = runGit("rev-parse", "HEAD").toString().trim();
      const oid = runGit("rev-parse", "HEAD:" + name)
        .toString()
        .trim();
      provenance.push(
        "compressed-" +
          format +
          " " +
          side +
          ": oid=" +
          oid +
          " mode=100644 encoded_bytes=" +
          encoded.length +
          " decoded_bytes=" +
          Buffer.byteLength(content) +
          " encoded_sha256=" +
          digest(encoded) +
          " decoded_sha256=" +
          digest(content),
      );
    }
    writeFileSync(path, gzipSync("working-copy-only"));
    for (const [i, helper] of oracles.entries()) {
      if (format === "json" && releases[i] === "v0.9.1") continue;
      const python = process.env.PYTHON || (process.platform === "win32" ? "python" : "python3");
      const observed = execFileSync(python, ["-I", "-B", "-c", probe, realpathSync(helper), base], {
        cwd: repo,
        encoding: "utf8",
      });
      assert.deepEqual(observed.trimEnd().split(/\r?\n/u), provenance);
    }
    bind({ name, provenance });
    const branch = ["--mode", "branch", "--base", base];
    const start = requests();
    const run = await review(
      "compressed",
      ["--expect-findings", "--max-prompt-bytes", "2000"],
      false,
      branch,
    );
    assert.equal(run.code, 0, run.diagnostic);
    assert.ok(requests() - start > 1);
    const previous = readFileSync(jsonPath),
      accepted = JSON.parse(previous).findings;
    assert.deepEqual(
      accepted.map((f) => [f.code_location, f.source_attribution]),
      [[{ file_path: name, line: 3 }, null]],
    );
    if (format === "sql") {
      const before = requests();
      const interrupted = await review("capture-interrupt", [], true, branch);
      assert.equal(interrupted.code, 130, interrupted.diagnostic);
      assert.equal(interrupted.status.status, "interrupted");
      assert.equal(interrupted.status.report_produced, false);
      assert.equal(requests(), before);
      assert.deepEqual(readFileSync(jsonPath), previous);
    }
    const damaged = gzipSync("checksum");
    damaged[damaged.length - 8] ^= 1;
    for (const bytes of [
      damaged,
      Buffer.concat([gzipSync("one"), gzipSync("two")]),
      Buffer.concat([gzipSync("one"), Buffer.from([0])]),
      gzipSync(Buffer.from([0xff])),
      gzipSync("contains\0nul"),
    ]) {
      writeFileSync(path, bytes);
      runGit("commit", "-qam", "invalid archive");
      const calls = requests();
      const rejected = await review("compressed", [], false, branch);
      assert.notEqual(rejected.code, 0);
      assert.equal(requests(), calls);
      assert.deepEqual(readFileSync(jsonPath), previous);
    }
    const corrupt = runGit("rev-parse", "HEAD").toString().trim();
    writeFileSync(path, gzipSync(newText));
    runGit("commit", "-qam", "valid archive over corrupt base");
    const calls = requests();
    assert.notEqual(
      (await review("compressed", [], false, ["--mode", "branch", "--base", corrupt])).code,
      0,
    );
    assert.equal(requests(), calls);
    assert.deepEqual(readFileSync(jsonPath), previous);
  }
  console.log(
    JSON.stringify({
      compressed_branch: true,
      formats: ["sql", "json"],
      decoded_finding_line: 3,
      oracle_releases: releases,
    }),
  );
}
