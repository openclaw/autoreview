import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, realpathSync, renameSync, rmSync, rmdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const link = "vendor/dependency";
const source = "upstream.txt";
const upstreamMarker = "dependency-source-is-outside-review-scope";
const suppressedPin = ".ssh/dependency";
const ignoredUrl = "https://unselected-include.invalid/repo.git";
const oracleCode = `import json,runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
root=Path.cwd()
with m["capture_storage"](root):
    try:
        bundle=m["build_bundle"](root,sys.argv[2],sys.argv[3] or None,"HEAD")
    except SystemExit as e:
        print(json.dumps({"refusal":str(e)}))
    else:
        text=m["materialize"](bundle.text)
        rows=[json.loads(line) for line in text.splitlines() if line.startswith('{"path":') and '"old":' in line]
        print(json.dumps({"rows":rows,"sha256":m["text_digest"](bundle.text),
                          "transitions":[s[12:] for s in text.splitlines() if s.startswith("transition: ")]}))`;

// Read the actual Codex request at the provider boundary. Other prompts, Git
// patch headers, and source text cannot stand in for an old/new pin record.
export function inspectGitlink(kind, request, state, good, bad, finding) {
  const prompt = request.input
    .flatMap((item) => Array.isArray(item.content) ? item.content : [])
    .find((item) => item.type === "input_text" && item.text.includes("# Gitlink Pin Changes"))?.text;
  assert.ok(prompt, kind + " must deliver a gitlink manifest");
  const lines = prompt.split("\n");
  const rows = lines
    .filter((line) => line.startsWith('{"path":') && line.includes('"old":'))
    .map((line) => JSON.parse(line));
  assert.deepEqual(rows, state.reference.rows);
  // Native repeats the same scope heading for independently partitionable units.
  assert.deepEqual([...new Set(lines.filter((line) => line.startsWith("transition: "))
    .map((line) => line.slice(12)))], state.reference.transitions);
  assert.ok(prompt.includes("superproject pins and integration only"));
  assert.ok(!prompt.includes(upstreamMarker), "dependency source reached the reviewer");
  assert.ok(!prompt.includes("wrong-local.invalid"), "caller URL override reached the reviewer");
  assert.ok(!prompt.includes(ignoredUrl), "unselected mapping include reached the reviewer");
  assert.ok(!prompt.includes(suppressedPin), "sensitive gitlink path reached the reviewer");
  if (kind === "gitlink-mutation") state.mutate();
  const at = (path, line) => ({ ...finding, code_location: { file_path: path, line } });
  if (kind === "gitlink-outside")
    return { ...bad, findings: [at(link + "/" + source, 1), at(link, 2)] };
  if (kind === "gitlink-pin-finding") return { ...bad, findings: [at(link, 1)] };
  if (kind === "gitlink-type-changes") {
    assert.ok(prompt.includes("+" + state.literal) && prompt.includes("-" + state.literal));
    return { ...bad, findings: [at(link, 2)] };
  }
  return good;
}

export async function qualifyGitlinks({ root, runGit, review, requests, jsonPath, oracles, releases, bind }) {
  const tagged = oracles[releases.indexOf("v0.12.0")];
  assert.ok(tagged, "gitlink qualification requires the v0.12.0 oracle");
  const repo = join(root, "gitlink-review");
  const dependency = join(repo, link);
  mkdirSync(dependency, { recursive: true });
  const git = (...args) => runGit("-C", repo, ...args).toString().trim();
  const nested = (...args) => runGit("-C", dependency, ...args).toString().trim();
  const nestedFile = join(dependency, source);
  const mapping = (url) => writeFileSync(join(repo, ".gitmodules"),
    '[submodule "selected-name"]\n\tpath = ' + link + "\n\turl = " + url + "\n");
  const setPin = (pin) => git("update-index", "--add", "--cacheinfo", "160000," + pin + "," + link);
  const reference = (mode, base = "") => JSON.parse(execFileSync(
    process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
    ["-I", "-B", "-c", oracleCode, realpathSync(tagged), mode, base],
    { cwd: repo, encoding: "utf8" },
  ));
  const oldUrl = "https://example.invalid/previous.git";
  const newUrl = "https://example.invalid/selected.git";
  git("init", "--template=", "-b", "main");
  nested("init", "--template=", "-b", "main");
  const pins = [];
  for (const label of ["first", "second", "third"]) {
    writeFileSync(nestedFile, upstreamMarker + " " + label + "\n");
    nested("add", source);
    nested("commit", "-qm", label);
    pins.push(nested("rev-parse", "HEAD"));
  }
  nested("checkout", "-q", "--detach", pins[0]);
  mapping(oldUrl);
  git("add", ".gitmodules");
  setPin(pins[0]);
  git("commit", "-qm", "establish the superproject pin");
  const base = git("rev-parse", "HEAD");
  git("submodule", "absorbgitdirs", "--", link);
  assert.match(readFileSync(join(dependency, ".git"), "utf8"), /^gitdir: /);
  git("config", "submodule.selected-name.url", "https://wrong-local.invalid/ignored.git");
  const row = (oldPin, newPin, before, after) => ({
    path: link, old: { mode: "160000", sha: oldPin, url: before },
    new: { mode: "160000", sha: newPin, url: after },
  });
  const expectRows = (oracle, transition, expected) => {
    assert.deepEqual(oracle.rows, [expected]);
    assert.deepEqual(oracle.transitions, [transition]);
    bind({ reference: oracle, mutate: () => writeFileSync(nestedFile, upstreamMarker + " mutated\n") });
  };
  const checkedReview = async (kind, target, exit, status, extra = []) => {
    const before = requests();
    const run = await review(kind, extra, false, target, repo);
    assert.equal(run.code, exit, run.diagnostic);
    assert.equal(run.status?.status, status, run.diagnostic);
    assert.ok(requests() > before, kind + " must reach the installed reviewer");
    return run;
  };
  try {
    nested("checkout", "-q", "--detach", pins[1]);
    mapping(newUrl);
    git("add", ".gitmodules");
    setPin(pins[1]);
    const updated = row(pins[0], pins[1], oldUrl, newUrl);
    expectRows(reference("local"), "base -> index", updated);
    await checkedReview("gitlink-staged", ["--mode", "local"], 0, "scoped-clean");

    git("commit", "-qm", "update selected pin and mapping");
    const head = git("rev-parse", "HEAD");
    const branch = ["--mode", "branch", "--base", base];
    const commit = ["--mode", "commit", "--commit", head];
    const branchOracle = reference("branch", base);
    expectRows(branchOracle, "merge-base -> HEAD", updated);
    const before = requests();
    const dry = await review("gitlink-branch", ["--dry-run"], false, branch, repo);
    assert.equal(dry.code, 0, dry.diagnostic);
    const identity = dry.diagnostic.match(/^bundle identity: (\{[^\n]*\})$/m);
    assert.ok(identity, dry.diagnostic);
    assert.deepEqual(JSON.parse(identity[1]), { base, head, bundle_sha256: branchOracle.sha256 });
    assert.equal(requests(), before);
    await checkedReview("gitlink-branch", branch, 0, "scoped-clean");
    expectRows(reference("commit"), "parent -> commit", updated);
    await checkedReview("gitlink-pin-finding", commit, 1, "findings");
    assert.deepEqual(JSON.parse(readFileSync(jsonPath)).findings[0].code_location, { file_path: link, line: 1 });
    await checkedReview("gitlink-outside", commit, 2, "incomplete");
    const outsideReport = JSON.parse(readFileSync(jsonPath));
    assert.equal(outsideReport.findings.length, 0);
    assert.deepEqual(outsideReport.scope_rejected_findings.map((f) => f.code_location), [
      { file_path: link + "/" + source, line: 1 }, { file_path: link, line: 2 },
    ]);

    nested("checkout", "-q", "--detach", pins[2]);
    expectRows(reference("local"), "index -> working_tree", row(pins[1], pins[2], newUrl, newUrl));
    await checkedReview("gitlink-auto-pin", ["--mode", "auto"], 0, "scoped-clean");
    const prior = readFileSync(jsonPath);
    const run = await review("gitlink-mutation", [], false, ["--mode", "local"], repo);
    assert.equal(run.code, 1, run.diagnostic);
    assert.equal(run.status?.reason, "source_changed", run.diagnostic);
    assert.deepEqual(readFileSync(jsonPath), prior);
    const refuses = async (pattern, mode) => {
      assert.match(reference("local").refusal, pattern);
      const calls = requests();
      const result = await review("gitlink-refused", [], false, ["--mode", mode], repo);
      assert.notEqual(result.code, 0, result.diagnostic);
      assert.equal(requests(), calls, "refused local evidence reached the reviewer");
      assert.deepEqual(readFileSync(jsonPath), prior);
    };
    await refuses(/uncommitted submodule contents/, "auto");
    nested("reset", "--hard", pins[1]);
    writeFileSync(nestedFile, upstreamMarker + " staged\n");
    nested("add", source);
    await refuses(/uncommitted submodule contents/, "auto");
    nested("reset", "--hard", pins[1]);
    const untracked = join(dependency, "untracked.txt");
    writeFileSync(untracked, "local to dependency\n");
    await refuses(/uncommitted submodule contents/, "auto");
    rmSync(untracked);

    // Keep the nested Git store but remove its checkout from the superproject.
    // The old/new commit pins must remain reviewable with an empty directory.
    renameSync(dependency, join(root, "parked-dependency"));
    mkdirSync(dependency);
    setPin(pins[2]);
    const modules = join(repo, ".gitmodules");
    writeFileSync(modules, readFileSync(modules, "utf8") +
      '[submodule "duplicate"]\n\tpath = ' + link + '\n\turl = https://example.invalid/duplicate.git\n');
    git("add", ".gitmodules");
    await refuses(/ambiguous .gitmodules/, "local");
    writeFileSync(join(root, "fixture-mapping.inc"),
      '[submodule "ignored"]\n\tpath = ' + link + '\n\turl = ' + ignoredUrl + '\n');
    writeFileSync(modules, "[include]\n\tpath = ../fixture-mapping.inc\n");
    git("add", ".gitmodules");
    expectRows(reference("local"), "base -> index", row(pins[1], pins[2], newUrl, null));
    await checkedReview("gitlink-uninitialized", ["--mode", "local"], 0, "scoped-clean");

    const ordinary = "vendor/ordinary.txt";
    const literal = "Subproject commit " + pins[0] + "-dirty";
    const regularBytes = "ordinary source\n" + literal + "\n";
    writeFileSync(join(repo, ordinary), regularBytes);
    git("add", "--", ordinary);
    git("commit", "-qm", "establish uninitialized pin and ordinary source");
    rmdirSync(dependency);
    writeFileSync(dependency, regularBytes);
    const blob = git("hash-object", "-w", "--", link);
    git("update-index", "--add", "--cacheinfo", "100644," + blob + "," + link);
    rmSync(join(repo, ordinary));
    mkdirSync(join(repo, ordinary));
    git("update-index", "--add", "--cacheinfo", "160000," + pins[0] + "," + ordinary);
    git("update-index", "--add", "--cacheinfo", "160000," + pins[1] + "," + suppressedPin);
    git("commit", "-qm", "replace regular and gitlink entries in both directions");
    const typeOracle = reference("commit");
    const regularSide = { mode: "100644", sha: null, url: null };
    assert.deepEqual(typeOracle.rows, [
      { path: link, old: { mode: "160000", sha: pins[2], url: null }, new: regularSide },
      { path: ordinary, old: regularSide, new: { mode: "160000", sha: pins[0], url: null } },
    ]);
    assert.deepEqual(typeOracle.transitions, ["parent -> commit"]);
    bind({ reference: typeOracle, literal });
    await checkedReview("gitlink-type-changes", ["--mode", "commit", "--commit", "HEAD"], 1, "findings");
    assert.deepEqual(JSON.parse(readFileSync(jsonPath)).findings[0].code_location, { file_path: link, line: 2 });
  } finally {
    bind(null);
  }
  console.log(JSON.stringify({ gitlink_review: true, oracle: "v0.12.0", absorbed_submodule: true }));
}
