import assert from "node:assert/strict";
import {copyFileSync,linkSync,mkdirSync,mkdtempSync,readFileSync,readdirSync,rmSync,writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {assemble,verify} from "./manifest.mjs";

const [qualified,source,revision,version,lock]=process.argv.slice(2);
const m=verify(source,revision,version);
assert.ok(m.targets.every(t=>t.skill["SKILL.md"] && t.skill["scripts/autoreview.ps1"]));
const root=mkdtempSync(join(tmpdir(),"autoreview-manifest-"));
try {
  const wrong=join(root,"release");
  mkdirSync(wrong);
  for(const file of readdirSync(source)) {
    if(file==="release-manifest.json") continue;
    // A copy on cross-device temporary storage keeps negative tests isolated.
    try {linkSync(join(source,file),join(wrong,file));} catch {copyFileSync(join(source,file),join(wrong,file));}
  }
  const manifest=join(wrong,"release-manifest.json");
  for(const mutate of [
    v=>{v.tag="v0.0.0";},v=>{v.source_revision="1".repeat(40);},v=>{v.targets.pop();},
    v=>{v.targets[1]=v.targets[0];},v=>{v.targets[0].executable.sha256="0".repeat(64);},
    v=>{v.targets[0].skill["SKILL.md"]="0".repeat(64);},v=>{v.targets[2].abi="musl";},
    v=>{for(const t of v.targets)t.skill["SKILL.md"]="0".repeat(64);},
    v=>{delete v.targets[0].skill["scripts/test-review-harness"];},
    v=>{v.targets[1].skill["scripts/test-review-harness.ps1"]="0".repeat(64);},
    v=>{v.npm_wrapper.filename="../untrusted";},
  ]) {
    const altered=structuredClone(m);
    mutate(altered);
    writeFileSync(manifest,JSON.stringify(altered));
    assert.throws(()=>verify(wrong,revision,version));
  }
  writeFileSync(manifest,JSON.stringify(m));
  const target=join(wrong,m.targets[0].archive.filename);
  rmSync(target);
  writeFileSync(target,"changed release bytes");
  assert.throws(()=>verify(wrong,revision,version));
  assert.throws(()=>assemble(qualified,join(root,"wrong-lock"),revision,version,"0".repeat(64)));
  assert.ok(readFileSync(join(source,"autoreview.rb"),"utf8").includes("on_linux do"));
  console.log("six-target manifest, altered artifacts, identity and selection checks passed");
} finally {rmSync(root,{recursive:true,force:true});}
