import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {copyFileSync,linkSync,mkdirSync,mkdtempSync,readFileSync,readdirSync,rmSync,writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {assemble,targets,verify} from "./manifest.mjs";

const [qualified,source,revision,version,lock]=process.argv.slice(2);
const m=verify(source,revision,version);
assert.ok(m.targets.every(t=>t.skill["SKILL.md"] && t.skill["scripts/autoreview.ps1"]));
const root=mkdtempSync(join(tmpdir(),"autoreview-manifest-"));
try {
  // A valid receipt for a different crate must not qualify that host for the
  // canonical crate, even when both packages claim the same source revision.
  const drift=join(root,"qualified");
  mkdirSync(drift);
  for(const [runner] of targets.slice(0,2)) {
    const from=join(qualified,"packages-"+runner), to=join(drift,"packages-"+runner);
    mkdirSync(to);
    for(const file of readdirSync(from)) {
      try {linkSync(join(from,file),join(to,file));} catch {copyFileSync(join(from,file),join(to,file));}
    }
  }
  const changed=join(drift,"packages-"+targets[1][0]);
  const receiptFile=join(changed,"qualification.json");
  const receipt=JSON.parse(readFileSync(receiptFile));
  const crateFile=join(changed,receipt.crate.filename);
  const crateBytes=Buffer.concat([readFileSync(crateFile),Buffer.from("different packaged source")]);
  rmSync(crateFile); rmSync(receiptFile);
  writeFileSync(crateFile,crateBytes);
  receipt.crate.sha256=createHash("sha256").update(crateBytes).digest("hex");
  writeFileSync(receiptFile,JSON.stringify(receipt));
  assert.throws(()=>assemble(drift,join(root,"wrong-crate"),revision,version,lock),/same canonical source crate/);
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
  const brew=join(wrong,m.homebrew.filename);
  const originalBrew=readFileSync(brew);
  const changedBrew=Buffer.concat([originalBrew,Buffer.from("\n# Synthetic formula drift.\n")]);
  rmSync(brew);
  writeFileSync(brew,changedBrew);
  const altered=structuredClone(m);
  altered.homebrew.sha256=createHash("sha256").update(changedBrew).digest("hex");
  writeFileSync(manifest,JSON.stringify(altered));
  assert.throws(()=>verify(wrong,revision,version),/Homebrew formula does not match the verified release archives/);
  assert.deepEqual(readFileSync(join(source,m.homebrew.filename)),originalBrew);
  writeFileSync(brew,originalBrew);
  writeFileSync(manifest,JSON.stringify(m));
  const target=join(wrong,m.targets[0].archive.filename);
  rmSync(target);
  writeFileSync(target,"changed release bytes");
  assert.throws(()=>verify(wrong,revision,version));
  assert.throws(()=>assemble(qualified,join(root,"wrong-lock"),revision,version,"0".repeat(64)));
  assert.ok(readFileSync(join(source,"autoreview.rb"),"utf8").includes("on_linux do"));
  console.log("six-target manifest, canonical crate, altered artifacts, identity and selection checks passed");
} finally {rmSync(root,{recursive:true,force:true});}
