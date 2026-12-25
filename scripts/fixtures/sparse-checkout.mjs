import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { delimiter, dirname, join } from "node:path";

export async function qualifySparse({root, gitBinary, home, runGit, review, requests, jsonPath, oracles, releases}) {
  const repo = join(root,"sparse-project");
  const inRepo = (dir, ...args) => runGit("-C",dir,...args).toString();
  const git = (...args) => inRepo(repo,...args);
  mkdirSync(repo);
  git("init","--template=");
  for (const dir of ["visible","outside"]) mkdirSync(join(repo,dir));
  const file = join(repo,"visible","discount.js");
  const source = "function threshold(total) {\n  // Include exactly 100.\n  return total >= 100;\n}\n";
  writeFileSync(file,source);
  writeFileSync(join(repo,"outside","private.txt"),"outside-cone-test-marker\n");
  git("add","-A"); git("commit","-qm","sparse baseline");
  const oracle = realpathSync(oracles[releases.indexOf("v0.12.0")]);
  const capture = `import json,runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
with m["capture_storage"](Path.cwd()):
    b=m["build_bundle"](Path.cwd(),"local",None,"HEAD")
    print(json.dumps(sorted(b.paths)))`;
  function configure(dir, kind) {
    if (kind === "sparse-disabled") {
      inRepo(dir, "sparse-checkout", "disable");
      return;
    }
    const cone = kind === "sparse-cone";
    inRepo(dir, "sparse-checkout", "init", cone ? "--cone" : "--no-cone", cone ? "--sparse-index" : "--no-sparse-index");
    inRepo(dir, "sparse-checkout", "set", cone ? "visible" : "/visible/*");
  }
  for (const kind of ["sparse-cone", "sparse-pattern", "sparse-disabled"]) {
    configure(repo, kind);
    assert.equal(existsSync(join(repo,"outside","private.txt")),kind === "sparse-disabled");
    writeFileSync(file,source.replace(">= 100","> 100"));
    const paths = JSON.parse(execFileSync(process.env.PYTHON || (process.platform==="win32" ? "python":"python3"),
      ["-I","-B","-c",capture,oracle], {
        cwd:repo, encoding:"utf8",
        env:{...process.env, PATH:dirname(gitBinary) + delimiter + process.env.PATH,
          HOME:home, USERPROFILE:home, GIT_CONFIG_GLOBAL:join(home,".gitconfig")},
      }));
    assert.deepEqual(paths,["visible/discount.js"]);
    const result = await review(kind,["--expect-findings"],false,["--mode","local"],repo);
    assert.equal(result.code,0,result.diagnostic);
    assert.deepEqual(JSON.parse(readFileSync(jsonPath)).findings[0].code_location,{file_path:"visible/discount.js",line:3});
    writeFileSync(file,source);
  }
  const linked = join(root, "sparse-linked");
  git("worktree", "add", "--detach", linked, "HEAD");
  configure(linked, "sparse-cone");
  assert.ok(existsSync(join(repo, "outside", "private.txt")));
  assert.ok(!existsSync(join(linked, "outside", "private.txt")));
  const linkedFile = join(linked, "visible", "discount.js");
  writeFileSync(linkedFile, source.replace(">= 100", "> 100"));
  inRepo(linked, "add", "--", "visible/discount.js");
  writeFileSync(linkedFile, source);
  const indexPath = inRepo(linked, "rev-parse", "--path-format=absolute", "--git-path", "index").trim();
  const index = readFileSync(indexPath);
  const staged = await review("mixed-sparse", ["--expect-findings"], false, ["--mode","auto"], linked);
  assert.equal(staged.code, 0, staged.diagnostic);
  const finding = JSON.parse(readFileSync(jsonPath)).findings[0];
  assert.deepEqual(finding.code_location, {file_path:"visible/discount.js", line:3});
  assert.equal(finding.source_attribution.target, "index");
  assert.equal(finding.source_attribution.source_id, "git:" + inRepo(linked, "rev-parse", ":visible/discount.js").trim() + ":100644");
  assert.deepEqual(readFileSync(indexPath), index, "review changed the live sparse index");
  configure(repo, "sparse-cone");
  git("update-index","--skip-worktree","visible/discount.js"); rmSync(file);
  const prior = readFileSync(jsonPath), before = requests();
  const masked = await review("sparse-masked",[],false,["--mode","local"],repo);
  assert.notEqual(masked.code,0);
  assert.match(masked.diagnostic,/masked index entry/);
  assert.equal(requests(),before);
  assert.deepEqual(readFileSync(jsonPath),prior);
  console.log(JSON.stringify({sparse_checkout:["cone","non-cone","disabled"],masked_refusal:true,linked_staged_defect:true,oracle:"v0.12.0"}));
}
