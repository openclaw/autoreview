// Development oracle only. The operator CLI and the published crate are Rust.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const [helper, binary] = process.argv.slice(2).map((value) => resolve(value));
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
// v0.9.1 and the development contract in SPEC.md contain the same helper.
assert.equal(digest(readFileSync(helper)), "ec12a9767b33f5f1cf9172879626d1399c4b0e41ea6177a15c60980ac385ba47");
const python = process.env.PYTHON || (process.platform === "win32" ? "python" : "python3");
const repo = mkdtempSync(join(tmpdir(), "autoreview-reference-"));
const run = (cmd, args) => execFileSync(cmd, args, { cwd: repo, encoding: "utf8" });
try {
  const git = (...args) => run("git", ["-c", "user.name=Test", "-c", "user.email=test@example.invalid",
    "-c", "commit.gpgSign=false", "-c", "core.autocrlf=false", ...args]).trimEnd();
  git("init", "-q");
  const name = "report.txt";
  writeFileSync(join(repo, name), "committed candidate\n");
  git("add", "--", name);
  git("commit", "-qm", "candidate");
  const commit = git("rev-parse", "HEAD");
  writeFileSync(join(repo, name), "staged candidate\n");
  git("add", "--", name);
  writeFileSync(join(repo, name), "working candidate\n");
  const oracle = `
from hashlib import sha256
from pathlib import Path
import json, runpy, sys
m = runpy.run_path(sys.argv[1])
s = m["capture_source_context"](Path.cwd(), sys.argv[3], sys.argv[2])
kind, oid, mode = s.source.identity.split(":")
assert kind == "git"
content = s.source.content.encode("utf-8")
print(json.dumps(dict(commit=s.commit, blob=oid, mode=mode, path=s.raw_path,
                      bytes=len(content), sha256=sha256(content).hexdigest())))
`;
  const reference = JSON.parse(run(python, ["-I", "-B", "-c", oracle, helper, commit, name]));
  const native = JSON.parse(run(binary, ["capture", "--commit", commit, "--path", name]));
  assert.deepEqual(native, reference);
  for (const [cmd, args, executable] of [[python, ["-I", "-B", helper, "--version"], helper],
                                         [binary, ["--version"], binary]]) {
    assert.equal(run(cmd, args).trimEnd(), "autoreview source-sha256:" + digest(readFileSync(executable)));
  }
  console.log("v0.9.1 comparison passed for committed text identity and both version probes");
} finally {
  rmSync(repo, { recursive: true, force: true });
}
