import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export function inspectLocalBinary(kind, input, state) {
  assert.ok(input.includes(state.blob) && input.includes("mode 100644"));
  assert.ok(input.includes("Binary files ") && input.includes("metadata only"));
  assert.ok(!input.includes("bytes-from-removed-binary"));
  assert.ok(input.includes(kind === "local-binary-unstaged" ? "# Unstaged Diff" : "# Staged Diff"));
  if (kind === "local-binary-readded") {
    assert.ok(input.includes("text replacement for removed asset"));
    assert.ok(
      input.includes("record_id=" + state.record),
      "removed binary changed its mixed record identity",
    );
  }
}

export async function qualifyLocalBinary({
  root,
  runGit,
  review,
  requests,
  jsonPath,
  oracles,
  releases,
  bind,
}) {
  const repo = join(root, "local-binary");
  mkdirSync(repo);
  const git = (...args) =>
    runGit("-C", repo, ...args)
      .toString()
      .trim();
  const asset = join(repo, "former.bin"),
    file = join(repo, "discount.js");
  git("init", "--template=", "-b", "main");
  git("config", "core.autocrlf", "false");
  const threshold = "function discount(total) {\n  // inclusive\n  return total >= 100;\n}\n";
  writeFileSync(asset, Buffer.from("\0bytes-from-removed-binary\xff", "latin1"));
  writeFileSync(file, threshold);
  git("add", "-A");
  git("commit", "-qm", "initial binary and text");
  const head = git("rev-parse", "HEAD"),
    blob = git("rev-parse", "HEAD:former.bin");
  const helper = realpathSync(oracles[releases.indexOf("v0.12.0")]);
  const oracle = () =>
    JSON.parse(
      execFileSync(
        process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
        [
          "-I",
          "-B",
          "-c",
          `import json,runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
with m['capture_storage'](Path.cwd()):
 b=m['local_bundle'](Path.cwd(),sys.argv[2])
 assert 'Binary files ' in m['materialize'](b.text) and 'bytes-from-removed-binary' not in m['materialize'](b.text)
 print(json.dumps({'paths':sorted(b.paths),'records':[r.identity for r in b.mixed]}))`,
          helper,
          head,
        ],
        { cwd: repo, encoding: "utf8" },
      ),
    );
  rmSync(asset);
  writeFileSync(file, threshold.replace(">= 100", "> 100"));
  const target = ["--mode", "local", "--base", head];
  for (const kind of ["local-binary-unstaged", "local-binary-staged", "local-binary-readded"]) {
    if (kind === "local-binary-staged") git("add", "-u");
    if (kind === "local-binary-readded")
      writeFileSync(asset, "text replacement for removed asset\n");
    const reference = oracle();
    assert.deepEqual(reference.paths, ["discount.js", "former.bin"]);
    assert.equal(reference.records.length, kind === "local-binary-readded" ? 1 : 0);
    bind({ blob, record: reference.records[0] });
    const outcome = await review(kind, ["--expect-findings"], false, target, repo);
    assert.equal(outcome.code, 0, outcome.diagnostic);
    assert.equal(
      JSON.parse(readFileSync(jsonPath)).findings[0].code_location.file_path,
      "discount.js",
    );
  }
  const before = requests(),
    prior = readFileSync(jsonPath);
  for (const staged of [false, true]) {
    git("reset", "--hard", head);
    writeFileSync(asset, Buffer.from("\0changed-binary"));
    if (staged) {
      git("add", "--", "former.bin");
      rmSync(asset);
    }
    const outcome = await review("local-binary-invalid", [], false, target, repo);
    assert.notEqual(outcome.code, 0);
  }
  assert.equal(requests(), before);
  assert.deepEqual(readFileSync(jsonPath), prior);
  console.log(
    JSON.stringify({
      local_binary_deletion: true,
      unstaged: true,
      staged: true,
      text_readdition: true,
      release_record_identity: true,
      former_bytes_sent: false,
    }),
  );
}
