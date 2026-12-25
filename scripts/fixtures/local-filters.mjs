import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { chmodSync, mkdirSync, readFileSync, realpathSync, symlinkSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export async function qualifyLocalFilters({
  root,
  home,
  runGit,
  review,
  requests,
  jsonPath,
  oracles,
  releases,
}) {
  const repo = join(root, "filter-project");
  mkdirSync(repo);
  const git = (...args) => runGit("-C", repo, ...args);
  const settings = join(home, "filter-settings");
  const homeGit = join(home, ".config", "git");
  const callerGit = join(root, "caller-xdg", "git");
  mkdirSync(homeGit, { recursive: true });
  mkdirSync(callerGit, { recursive: true });
  const overrides = { XDG_CONFIG_HOME: join(root, "caller-xdg"), GIT_CONFIG_GLOBAL: join(callerGit, "config") };
  const oracle = realpathSync(oracles[releases.indexOf("v0.12.0")]);
  const inspect = `import json,runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
with m["capture_storage"](Path.cwd()):
    try:
        bundle=m["build_bundle"](Path.cwd(),"local",None,"HEAD")
        text=m["materialize"](bundle.text)
        print(json.dumps({"selected": "return total > 100;" in text, "paths": sorted(bundle.paths),
            "zero_context": "@@ -3 +3 @@" in text}))
    except SystemExit:
        print(json.dumps({"selected":False}))`;
  const reference = () =>
    JSON.parse(
      execFileSync(
        process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
        ["-I", "-B", "-c", inspect, oracle],
        { cwd: repo, encoding: "utf8", env: { ...process.env, HOME: home, USERPROFILE: home, ...overrides } },
      ),
    );
  const source =
    "export function discounted(total) {\n  // Include exactly 100.\n  return total >= 100;\n}\n";
  git("init", "--template=", "-b", "main");
  writeFileSync(join(repo, "discount.js"), source);
  writeFileSync(join(repo, ".gitattributes"), "*.dat filter=fixture=delta\n*.js diff=Selected\n");
  git("add", "--", "discount.js", ".gitattributes");
  git("commit", "-qm", "establish unfiltered text");
  writeFileSync(join(repo, "discount.js"), source.replace(">= 100", "> 100"));
  const driver = "filter.fixture=delta";
  git("config", "--file", settings, driver + ".clean", "autoreview-fixture-conversion-unavailable");
  git("config", "--file", settings, "diff.context", "0");
  git("config", "--file", settings, "diff.renames", "copies");
  for (const [key, value] of [
    ["diff.tool", "unused-fixture-tool"], ["diff.guitool", "unused-fixture-guitool"],
    ["diff.color", "always"], ["diff.colorMoved", "zebra"],
    ["diff.colorMovedWS", "ignore-space-change"], ["diff.wsErrorHighlight", "all"],
    ["diff.wordRegex", "[[:alpha:]]+"], ["diff.Selected.wordRegex", "[[:alnum:]]+"],
    ["diff.dirstat", "files,10"], ["diff.statNameWidth", "30"], ["diff.statGraphWidth", "20"],
  ]) git("config", "--file", settings, key, value);
  git("config", "--file", settings, "diff.Selected.command", "autoreview-fixture-diff-unavailable");
  git("config", "--file", settings, "diff.Selected.textconv", "autoreview-fixture-textconv-unavailable");
  git("config", "--local", "include.path", "~/filter-settings");
  writeFileSync(join(repo, "excluded.js"), "excluded-by-home-config\n");
  writeFileSync(join(repo, "selected.txt"), "selected-by-home-config\n");
  const callerIgnores = join(callerGit, "ignore");
  writeFileSync(callerIgnores, "selected.txt\n");
  git("config", "--file", overrides.GIT_CONFIG_GLOBAL, "core.excludesFile", callerIgnores.replaceAll("\\", "/"));
  writeFileSync(join(callerGit, "attributes"), "*.js filter=fixture=delta\n");
  assert.deepEqual(reference(), { selected: true, paths: ["discount.js", "selected.txt"], zero_context: true });
  let calls = requests();
  const live = await review(
    "filter-unused",
    ["--expect-findings"],
    false,
    ["--mode", "auto"],
    repo,
    overrides,
  );
  assert.equal(live.code, 0, live.diagnostic);
  assert.equal(live.status.status, "findings");
  assert.equal(requests(), calls + 1);
  let prior = readFileSync(jsonPath);
  assert.deepEqual(JSON.parse(prior).findings[0].code_location, {
    file_path: "discount.js",
    line: 3,
  });
  const check = async (expected) => {
    assert.equal(reference().selected, expected, "unexpected result from v0.12.0");
    calls = requests();
    const run = await review("filter-dry", ["--dry-run"], false, ["--mode", "local"], repo, overrides);
    assert.equal(run.code === 0, expected, run.diagnostic);
    assert.equal(requests(), calls);
    assert.deepEqual(readFileSync(jsonPath), prior);
  };
  git("config", "--file", settings, "diff.colorMoved", "invalid-fixture-mode");
  await check(false);
  git("config", "--file", settings, "diff.colorMoved", "zebra");
  git("config", "--file", settings, "diff.Selected.binary", "true");
  await check(false);
  git("config", "--file", settings, "--unset", "diff.Selected.binary");
  git("config", "--file", settings, "diff.selected.binary", "true");
  await check(true);
  git("config", "--file", settings, "--unset", "diff.selected.binary");
  const defaultAttributes = join(homeGit, "attributes");
  writeFileSync(defaultAttributes, "*.js filter=fixture=delta\n", { flag: "wx" });
  const rules = join(repo, "review-rules", "attributes");
  const info = join(repo, ".git", "info");
  mkdirSync(info, { recursive: true });
  writeFileSync(join(info, "exclude"), "/review-rules/\n", { flag: "a" });
  mkdirSync(join(repo, "review-rules"));
  await check(false);
  git("config", "--file", settings, "core.attributesFile", "./review-rules/attributes");
  await check(true);
  writeFileSync(rules, "*.js filter=fixture=delta\n");
  await check(false);
  const unreadable = process.platform !== "win32" && process.getuid() !== 0;
  if (unreadable) {
    chmodSync(rules, 0);
    try { await check(true); } finally { chmodSync(rules, 0o600); }
  }
  writeFileSync(rules, "*.js !filter\n");
  assert.equal(reference().selected, true);
  calls = requests();
  const changedRules = await review("configured-attributes-changed", [], false, ["--mode", "auto"], repo, overrides);
  assert.equal(changedRules.status.reason, "source_changed", changedRules.diagnostic);
  assert.equal(requests(), calls + 1);
  assert.deepEqual(readFileSync(jsonPath), prior);
  git("config", "--file", settings, "--unset", "core.attributesFile");
  unlinkSync(defaultAttributes);
  git("config", "--file", settings, "diff.orderFile", "review-rules/missing-order");
  await check(false);
  git("checkout", "--", "discount.js");
  assert.deepEqual(reference().paths, ["selected.txt"]);
  calls = requests();
  const untracked = await review("filter-untracked-order", ["--dry-run"], false, ["--mode","local"], repo, overrides);
  assert.equal(untracked.code, 0, untracked.diagnostic);
  assert.equal(requests(), calls);
  assert.deepEqual(readFileSync(jsonPath), prior);
  git("config", "--file", settings, "--unset", "diff.orderFile");
  writeFileSync(join(repo, "discount.js"), source.replace(">= 100", "> 100"));
  writeFileSync(join(repo, ".gitattributes"), "*.js filter=fixture=delta\n");
  await check(false);
  const attributes = join(info, "attributes");
  writeFileSync(attributes, "*.js !filter\n", { flag: "wx" });
  try {
    assert.equal(reference().selected, true);
    calls = requests();
    const overridden = await review("filter-overridden", ["--expect-findings"], false, ["--mode", "local"], repo, overrides);
    assert.equal(overridden.code, 0, overridden.diagnostic);
    assert.equal(overridden.status.status, "findings");
    assert.equal(requests(), calls + 1);
    prior = readFileSync(jsonPath);
    assert.deepEqual(JSON.parse(prior).findings[0].code_location, { file_path: "discount.js", line: 3 });
    calls = requests();
    const changed = await review("filter-attributes-changed", [], false, ["--mode", "local"], repo, overrides);
    assert.equal(changed.status.reason, "source_changed", changed.diagnostic);
    assert.equal(requests(), calls + 1);
    assert.deepEqual(readFileSync(jsonPath), prior);
    writeFileSync(join(repo, ".gitattributes"), "*.js !filter\n");
    await check(false);
  } finally {
    unlinkSync(attributes);
    writeFileSync(join(repo, ".gitattributes"), "*.js filter=fixture=delta\n");
  }
  if (process.platform !== "win32") {
    const external = join(home, "linked-attributes");
    writeFileSync(external, "*.js !filter\n");
    symlinkSync(external, attributes);
    try {
      calls = requests();
      const linked = await review("filter-linked", ["--dry-run"], false, ["--mode", "local"], repo, overrides);
      assert.notEqual(linked.code, 0);
      assert.equal(requests(), calls);
      assert.deepEqual(readFileSync(jsonPath), prior);
    } finally { unlinkSync(attributes); }
  }
  git("config", "--file", settings, "--add", driver + ".clean", "");
  await check(true);
  git(
    "config",
    "--file",
    settings,
    driver + ".process",
    "autoreview-fixture-conversion-unavailable",
  );
  await check(false);
  git("config", "--file", settings, "--add", driver + ".process", "");
  git("config", "--file", settings, driver + ".required", "yes");
  await check(false);
  git("config", "--file", settings, "--add", driver + ".required", "off");
  await check(true);
  for (const field of ["clean", "process", "smudge"]) {
    writeFileSync(settings, '[filter "unused"]\n' + field + "\n" + field + ' = ""\n');
    await check(false);
  }
  console.log(
    JSON.stringify({
      local_filters: true,
      explicit_repository_attributes: true,
      unreadable_attributes_checked: unreadable,
      missing_order_with_untracked_only: true,
      oracle: "v0.12.0",
      unused_driver: "findings",
      active_conversion: "refused",
      previous_report_preserved: true,
    }),
  );
}
