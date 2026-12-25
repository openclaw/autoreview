import assert from "node:assert/strict";
import { lstatSync, readFileSync, readlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export function stageFixtureSymlink(root, repo, runGit, name, target) {
  const git = (...args) => runGit("-C", repo, ...args).toString().trim();
  const emulated = process.platform === "win32";
  git("config", "core.symlinks", emulated ? "false" : "true");
  const payload = join(root, "fixture-link-target");
  writeFileSync(payload, target);
  const blob = git("hash-object", "-w", "--no-filters", payload);
  git("update-index", "--add", "--cacheinfo", `120000,${blob},${name}`);
  git("checkout-index", "--force", "--", name);
  assert.equal(git("ls-files", "--stage", "--", name), `120000 ${blob} 0\t${name}`);
  const path = join(repo, name);
  assert.equal(lstatSync(path).isSymbolicLink(), !emulated);
  assert.equal(emulated ? readFileSync(path, "utf8") : readlinkSync(path), target);
  assert.equal(git("diff", "--name-only", "--", name), "");
}
