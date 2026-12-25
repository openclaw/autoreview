import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { stageFixtureSymlink } from "./tracked-symlink.mjs";

const marker = "[security-sensitive review material omitted before model review]";
const visible = [
  "discount.js",
  "packages/token/package.json",
  ".github/workflows/secret-scan.yml",
  ".env.example",
  "tokenizer.py",
];
const hidden = [
  ".env",
  "vault/credentials/prod.json",
  ".ssh/config",
  "tokens/refresh.json.gz",
  "vault/credentials/.rs",
];

export function inspectOmission(kind, input, good, bad) {
  assert.ok(input.includes(marker), "reviewer did not receive the omission marker");
  for (const sentinel of [
    "private-fixture-row",
    "unrelated-fixture-line",
    "vault/credentials/prod.json",
    ".ssh/config",
    "tokens/refresh.json.gz",
    "vault/credentials/.rs",
  ])
    assert.ok(!input.includes(sentinel), "omitted material reached model input");
  if (kind === "omission-only") {
    assert.ok(input.includes("Omitted tracked changes: 0; omitted untracked files: 1."));
    assert.ok(!input.includes("Zero selected changes"));
    return good;
  }
  if (kind === "omission-deletion") {
    assert.ok(input.includes("discount.js"));
    return bad;
  }
  for (const path of visible) assert.ok(input.includes(path), path);
  assert.ok(input.includes("-../guide-before") && input.includes("+../guide-after"));
  assert.ok(!input.includes("referent-content-sentinel"));
  if (kind === "omission-local")
    assert.ok(input.includes("Omitted tracked changes: 5; omitted untracked files: 1."));
  if (kind === "omission-links")
    assert.ok(input.includes("Omitted tracked changes: 5; omitted untracked files: 2."));
  return bad;
}

export async function qualifyOmittedText({
  root,
  home,
  runGit,
  review,
  oracles,
  releases,
  requests,
  jsonPath,
}) {
  const repo = join(root, "omissions");
  mkdirSync(repo);
  const git = (...args) =>
    runGit("-C", repo, ...args)
      .toString()
      .trim();
  const put = (p, data) => {
    const path = join(repo, p);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, data);
  };
  git("init", "--template=", "-b", "main");
  git("config", "core.autocrlf", "false");
  const distant = "context\n".repeat(12) + "unrelated-fixture-line\n";
  for (const path of visible)
    put(
      path,
      path === "discount.js"
        ? "function threshold(total) {\n  // inclusive\n  return total >= 100;\n}\n"
        : "public initial value\n" + distant,
    );
  for (const path of hidden) put(path, "private-fixture-row before\n");
  git("add", "-f", "-A");
  for (const target of ["guide-before", "guide-after"])
    writeFileSync(join(root, target), "referent-content-sentinel\n");
  stageFixtureSymlink(root, repo, runGit, "guide.png", "../guide-before");
  git("commit", "-qm", "initial mixed visibility");
  const base = git("rev-parse", "HEAD");
  for (const path of visible)
    put(
      path,
      path === "discount.js"
        ? "function threshold(total) {\n  // inclusive\n  return total > 100;\n}\n"
        : "public changed value\n" + distant,
    );
  for (const path of hidden) put(path, "private-fixture-row after\n");
  git("add", "-A");
  stageFixtureSymlink(root, repo, runGit, "guide.png", "../guide-after");
  git("commit", "-qm", "private-fixture-row in the commit message");
  const branch = ["--mode", "branch", "--base", base],
    commit = ["--mode", "commit", "--commit", "HEAD"];
  const oracle = oracles[releases.indexOf("v0.12.0")];
  assert.ok(oracle);
  const reference = (target) => {
    const code = `import runpy,sys,json
from pathlib import Path
m=runpy.run_path(sys.argv[1])
with m['capture_storage'](Path.cwd()):
    b=m[sys.argv[2]+'_bundle'](Path.cwd(),*([sys.argv[3]] if sys.argv[2]=='branch' else ['HEAD'] if sys.argv[2]=='commit' else []))
    print(json.dumps({'paths':sorted(b.paths),'marker':m['REVIEW_SECURITY_OMISSION'] in m['materialize'](b.text),'leaked':'private-fixture-row' in m['materialize'](b.text)}))`;
    const output = execFileSync(
      process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
      ["-I", "-B", "-c", code, realpathSync(oracle), target, base],
      {
        cwd: repo,
        encoding: "utf8",
        env: {
          ...process.env,
          HOME: home,
          USERPROFILE: home,
          GIT_CONFIG_GLOBAL: join(home, ".gitconfig"),
        },
      },
    );
    return JSON.parse(output);
  };
  const expected = { paths: [...visible, "guide.png"].sort(), marker: true, leaked: false };
  for (const [name, args] of [
    ["commit", commit],
    ["branch", branch],
  ]) {
    assert.deepEqual(reference(name), expected);
    const run = await review("omission-" + name, ["--expect-findings"], false, args, repo);
    assert.equal(run.code, 0, run.diagnostic);
    assert.equal(run.status.status, "findings");
  }
  git("reset", "--soft", base);
  put(".env.untracked", "private-fixture-row untracked\n");
  assert.deepEqual(reference("local"), expected);
  const local = ["--mode", "local"];
  const staged = await review("omission-local", ["--expect-findings"], false, local, repo);
  assert.equal(staged.code, 0, staged.diagnostic);
  const guide = join(repo, "guide.png");
  const report = readFileSync(jsonPath);
  const calls = requests();
  if (process.platform === "win32") writeFileSync(guide, "../guide-working");
  else {
    rmSync(guide);
    symlinkSync("../guide-working", guide);
  }
  const mixedLink = await review("omission-local", [], false, local, repo);
  assert.notEqual(mixedLink.code, 0);
  assert.match(mixedLink.diagnostic, /mixed source requires regular Git blobs/);
  assert.equal(requests(), calls);
  assert.deepEqual(readFileSync(jsonPath), report);
  git("checkout-index", "--force", "--", "guide.png");
  if (process.platform !== "win32") {
    const link = join(repo, "untracked-link");
    symlinkSync(join(repo, ".env"), link);
    rmSync(join(repo, ".ssh/config"));
    symlinkSync(join(repo, ".env"), join(repo, ".ssh/config"));
    assert.deepEqual(reference("local"), expected);
    const links = await review("omission-links", ["--expect-findings"], false, local, repo);
    assert.equal(links.code, 0, links.diagnostic);
    rmSync(link);
  }
  git("reset", "--hard", base);
  assert.deepEqual(reference("local"), { paths: [], marker: true, leaked: false });
  const only = await review("omission-only", [], false, local, repo);
  assert.equal(only.code, 0, only.diagnostic);
  assert.equal(only.status.status, "scoped-clean");
  rmSync(join(repo, ".env.untracked"));
  put(".env", Buffer.from([0, 1, 2, 3]));
  git("add", "--", ".env");
  git("commit", "-qm", "binary credential fixture");
  const before = requests();
  const denied = await review("omission-commit", [], false, commit, repo);
  assert.notEqual(denied.code, 0);
  assert.equal(requests(), before);
  rmSync(join(repo, ".env"));
  put("discount.js", "function threshold(total) {\n  // inclusive\n  return total > 100;\n}\n");
  git("add", "-A");
  git("commit", "-qm", "omit deleted binary credential");
  assert.deepEqual(reference("commit"), { paths: ["discount.js"], marker: true, leaked: false });
  const deleted = await review("omission-deletion", ["--expect-findings"], false, commit, repo);
  assert.equal(deleted.code, 0, deleted.diagnostic);
  console.log(
    JSON.stringify({
      omitted_text: true,
      scopes: ["commit", "branch", "local"],
      omission_only: true,
      sensitive_binary_refused: true,
    }),
  );
}
