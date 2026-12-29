import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {createHash} from "node:crypto";
import {basename,join,resolve} from "node:path";
import {pathToFileURL} from "node:url";
import {copyFileSync,existsSync,lstatSync,mkdirSync,readdirSync,readFileSync,writeFileSync} from "node:fs";
import {formula} from "../../packaging/homebrew/formula.mjs";

const skillFiles = ["SKILL.md","scripts/autoreview.ps1","scripts/test-review-harness","scripts/test-review-harness.ps1"];
const tar=process.platform==="win32"?join(process.env.SystemRoot,"System32","tar.exe"):"tar";

export const targets = [
  ["macos-15","darwin-arm64","aarch64-apple-darwin","macOS 15","Darwin"],
  ["macos-15-intel","darwin-x64","x86_64-apple-darwin","macOS 15","Darwin"],
  ["ubuntu-24.04-arm","linux-arm64","aarch64-unknown-linux-gnu","Ubuntu 24.04","glibc"],
  ["ubuntu-24.04","linux-x64","x86_64-unknown-linux-gnu","Ubuntu 24.04","glibc"],
  ["windows-11-arm","win32-arm64","aarch64-pc-windows-msvc","Windows 11","MSVC"],
  ["windows-2022","win32-x64","x86_64-pc-windows-msvc","Windows Server 2022","MSVC"],
];
const sha=file=>createHash("sha256").update(readFileSync(file)).digest("hex");
const desc=file=>({filename:basename(file),sha256:sha(file)});
function validateDescriptor(dir,record,filename) {
  assert.equal(record.filename,filename);
  assert.match(record.sha256,/^[0-9a-f]{64}$/);
  const file=join(dir,filename);
  assert.ok(lstatSync(file).isFile(),"expected a regular release file");
  assert.equal(sha(file),record.sha256,"release artifact digest mismatch for "+filename);
  return file;
}
function members(file) {
  return execFileSync(tar,["-tzf",file],{encoding:"utf8",maxBuffer:1024*1024}).trim().split("\n").map(s=>s.trimEnd());
}
function member(file,name) {
  return execFileSync(tar,["-xzOf",file,name],{maxBuffer:64*1024*1024});
}
const byteSha=b=>createHash("sha256").update(b).digest("hex");
export function verifyDesktopHost(host) {
  assert.deepEqual(Object.keys(host).sort(),["label","product_type","cpu_architectures","os_version","build_number","os_64bit","process_architecture"].sort());
  assert.deepEqual([host.label,host.product_type,host.os_64bit,host.process_architecture],
    ["autoreview-windows-11-x64",1,true,"x64"]);
  assert.match(host.build_number,/^[0-9]+$/);
  assert.ok(Array.isArray(host.cpu_architectures) && host.cpu_architectures.length>0 && host.cpu_architectures.every(a=>a===9),"native x64 CPU required");
  assert.ok(Number(host.build_number)>=22000,"Windows 11 client build required");
  assert.equal(host.os_version,"10.0."+host.build_number);
}
export function verifyServerMxcRefusal(error,state) {
  const host=state.runner;
  assert.deepEqual([host.product_type,host.os_version,host.build_number,host.os_64bit,host.process_architecture],
    [3,"10.0.20348","20348",true,"x64"]);
  assert.ok(host.cpu_architectures.length>0 && host.cpu_architectures.every(a=>a===9));
  assert.equal(state.version,"codex-cli 0.179.0");
  // Windows exception status codes must not masquerade as an orderly CLI refusal.
  assert.ok(Number.isInteger(error.code) && error.code>0 && error.code<=255,"expected a genuine nonzero vendor exit");
  assert.equal(error.signal,null);
  assert.equal(error.killed,false);
  assert.equal(error.stdout,"");
  // Pinned vendor refusal before transport setup, observed in job 159781819896:
  // https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/exec-server/tests/file_system_windows.rs#L418-L426
  // https://github.com/openclaw/autoreview/actions/runs/51688785687/job/159781819896
  const reason="failed to load AGENTS.md instructions for environment `local`: failed to prepare fs sandbox: failed to prepare MXC sandbox: native MXC is unavailable on this executor";
  const lines=error.stderr.trim().split(/\r?\n/);
  assert.equal(lines.length,3);
  assert.equal(lines[0],"Reading additional input from stdin. Close stdin to start the turn.");
  assert.equal(lines[1].replace(/^\d{4}-\d{2}-\d{2}T[\d:.]+Z /,""),"ERROR codex_core::session: Failed to create session: "+reason);
  assert.equal(lines[2],"Error: thread/start: thread/start failed: error creating thread: "+reason+" (code -32603)");
  assert.deepEqual([state.provider_requests,state.review_requests,state.skill_selected,state.skill_requested,state.execution_requested,
    state.tool_result,state.report_exists,state.status_exists,state.session_exists],[0,0,false,false,false,false,false,false,false]);
  return {host:"codex",version:state.version,windows_sandbox:"mxc",runner:host,expected_refusal:"native MXC is unavailable on this executor",
    exit:error.code,provider_requests:0,review_requests:0,skill_selected:false,report_produced:false};
}
export function verifyDesktopReceipt(r,m,release,dir) {
  const target=m.targets.find(t=>t.platform==="win32-x64");
  const skillBody=member(join(dir,target.archive.filename),"skills/autoreview/SKILL.md").toString("utf8")
    .replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n/,"").trim();
  assert.deepEqual([r.schema_version,r.repository,r.workflow,r.source_revision,r.version,r.git_tag_object],
    [1,m.repository,".github/workflows/release.yml",m.source_revision,m.version,m.git_tag_object]);
  assert.deepEqual(r.qualification,m.qualification);
  assert.deepEqual(r.release,release);
  for(const id of [r.qualification.run_id,r.qualification.attempt,...(release?[release.run_id,release.attempt]:[])]) assert.match(id,/^[1-9][0-9]*$/);
  assert.deepEqual(r.archive,target.archive);
  assert.equal(r.ci_manifest_sha256,m.ci_manifest_sha256);
  assert.match(r.ci_provenance_sha256,/^[a-f0-9]{64}$/);
  assert.deepEqual(r.build,{name:"autoreview",version:m.version,source_revision:m.source_revision,
    target:target.target,executable_sha256:target.executable.sha256,os:"windows",arch:"x86_64"});
  assert.deepEqual(r.skill,target.skill);
  assert.deepEqual(Object.keys(r).sort(),["schema_version","repository","workflow","source_revision","version","git_tag_object",
    "qualification",...(release?["release"]:[]),"archive","ci_manifest_sha256","ci_provenance_sha256","build","skill","runner","operators"].sort());
  verifyDesktopHost(r.runner);
  assert.deepEqual(r.operators.map(o=>o.host),["codex","claude"]);
  for(const o of r.operators) {
    assert.deepEqual(Object.keys(o).sort(),["host","version","operator_sha256","reviewer_sha256","selected_directory",
      "selected_body_sha256","selected_skill_sha256","executed_sha256","tool_result","reviewer","review_requests","finding","status","exit","cleaned_up",
      ...(o.host==="codex"?["windows_sandbox"]:[])].sort());
    assert.match(o.version,o.host==="codex"?/^codex-cli [0-9]+\.[0-9]+\.[0-9]+$/:/^[0-9]+\.[0-9]+\.[0-9]+ \(Claude Code\)$/);
    for(const digest of [o.operator_sha256,o.reviewer_sha256,o.selected_body_sha256]) assert.match(digest,/^[a-f0-9]{64}$/);
    assert.deepEqual([o.selected_directory,o.executed_sha256,o.tool_result,o.reviewer,o.review_requests,o.finding,o.status,o.exit,o.cleaned_up],
      ["."+o.host+"/skills/autoreview",target.executable.sha256,true,"claude",1,"discount.js:3","findings",0,true]);
    assert.equal(o.selected_skill_sha256,target.skill["SKILL.md"]);
    assert.equal(o.selected_body_sha256,byteSha(skillBody));
    if(o.host==="codex") assert.equal(o.windows_sandbox,"mxc");
  }
  assert.equal(r.operators[0].reviewer_sha256,r.operators[1].operator_sha256);
  assert.equal(r.operators[1].reviewer_sha256,r.operators[1].operator_sha256);
  return r;
}
function publicDesktopReceipt(raw) {
  const {release,...receipt}=raw;
  // Transport identity admits this attempt but must not change immutable release bytes.
  const canonical=value=>Array.isArray(value)?value.map(canonical):value && typeof value==="object"
    ?Object.fromEntries(Object.keys(value).sort().map(key=>[key,canonical(value[key])])):value;
  return JSON.stringify(canonical(receipt),null,2)+"\n";
}
function checkArchive(dir,r,version,revision,withPackage=true) {
  const exe=r.platform.startsWith("win32")?"autoreview.exe":"autoreview";
  const archive=join(dir,r.archive.filename), nativePkg=join(dir,r.npm_platform.filename);
  const paths=[exe,"LICENSE","README.md","SPEC.md","skills/","skills/autoreview/","skills/autoreview/scripts/",
    "skills/autoreview/skill.json",...Object.keys(r.skill).map(k=>"skills/autoreview/"+k)];
  assert.deepEqual(members(archive).sort(),paths.sort());
  assert.equal(byteSha(member(archive,exe)),r.executable.sha256);
  for(const [name,digest] of Object.entries(r.skill)) assert.equal(byteSha(member(archive,"skills/autoreview/"+name)),digest);
  const receipt=JSON.parse(member(archive,"skills/autoreview/skill.json"));
  assert.deepEqual(receipt.files,r.skill);
  assert.deepEqual([receipt.schema_version,receipt.entrypoint,receipt.build.version,receipt.build.source_revision,receipt.build.target,receipt.build.executable_sha256],
    [1,"scripts/"+exe,version,revision,r.target,r.executable.sha256]);
  if(!withPackage) return;
  assert.deepEqual(members(nativePkg).sort(),["package/bin/"+exe,"package/package.json","package/LICENSE"].sort());
  assert.equal(byteSha(member(nativePkg,"package/bin/"+exe)),r.executable.sha256);
  const meta=JSON.parse(member(nativePkg,"package/package.json"));
  const [os,arch]=r.platform.split("-");
  assert.deepEqual([meta.name,meta.version,meta.os,meta.cpu,meta.libc],["@openclaw/autoreview-"+r.platform,version,[os],[arch],os==="linux"?["glibc"]:undefined]);
}
export function verifyTarget(dir,revision,version,platform) {
  const m=JSON.parse(readFileSync(join(dir,"release-manifest.json")));
  assert.deepEqual([m.schema_version,m.repository,m.source_revision,m.version,m.tag],[1,"openclaw/autoreview",revision,version,"v"+version]);
  const selected=m.targets.filter(t=>t.platform===platform);
  assert.equal(selected.length,1);
  const r=selected[0], [,expectedPlatform,target,floor,abi]=targets.find(t=>t[1]===platform);
  assert.deepEqual([r.platform,r.target,r.qualified_os,r.abi],[expectedPlatform,target,floor,abi]);
  const exe=platform.startsWith("win32")?"scripts/autoreview.exe":"scripts/autoreview";
  assert.deepEqual(Object.keys(r.skill).sort(),[...skillFiles,exe].sort());
  assert.equal(r.skill[exe],r.executable.sha256);
  validateDescriptor(dir,r.archive,"autoreview-"+version+"-"+platform+".tar.gz");
  checkArchive(dir,r,version,revision,false);
  return m;
}
export function assemble(input,output,revision,version,lockSha) {
  assert.match(revision,/^[0-9a-f]{40}$/);
  assert.match(version,/^\d+\.\d+\.\d+(?:-[a-zA-Z0-9.-]+)?$/);
  assert.match(lockSha,/^[a-f0-9]{64}$/);
  const plan=[], records=[];
  let crate,wrapper;
  let canonicalCrate;
  for(const [runner,platform,target,floor,abi] of targets) {
    const dir=join(input,"packages-"+runner);
    const r=JSON.parse(readFileSync(join(dir,"qualification.json")));
    assert.deepEqual([r.schema_version,r.platform,r.target,r.version,r.source_revision,r.lock_sha256],
      [1,platform,target,version,revision,lockSha],"qualification identity mismatch for "+runner);
    const exeName=platform.startsWith("win32")?"autoreview.exe":"autoreview";
    const platformName="openclaw-autoreview-"+platform+"-"+version+".tgz";
    const paths=[
      [r.executable,exeName],[r.archive,"autoreview-"+version+"-"+platform+".tar.gz"],
      [r.npm_platform,platformName],[r.npm_wrapper,"openclaw-autoreview-"+version+".tgz"],
      [r.crate,"openclaw-autoreview-"+version+".crate"],
    ];
    for(const [d,name] of paths) validateDescriptor(dir,d,name);
    if(canonicalCrate) assert.deepEqual(r.crate,canonicalCrate,"all targets must qualify the same canonical source crate");
    else canonicalCrate=r.crate;
    assert.deepEqual([r.skill.schema_version,r.skill.entrypoint,r.skill.build.version,r.skill.build.target,r.skill.build.source_revision,
      r.skill.build.executable_sha256,r.skill.files[r.skill.entrypoint]],
      [1,"scripts/"+exeName,version,target,revision,r.executable.sha256,r.executable.sha256]);
    for(const key of skillFiles) {
      const prior = records[0]?.skill[key];
      assert.match(r.skill.files[key],/^[a-f0-9]{64}$/);
      if(prior) assert.equal(r.skill.files[key],prior,"skill text differs between targets");
    }
    for(const d of [r.archive,r.npm_platform]) plan.push([join(dir,d.filename),d.filename]);
    const rawName="autoreview-"+version+"-"+platform+(exeName.endsWith(".exe")?".exe":"");
    plan.push([join(dir,exeName),rawName]);
    if(platform==="linux-x64") {
      crate=r.crate;wrapper=r.npm_wrapper;
      for(const d of [crate,wrapper]) plan.push([join(dir,d.filename),d.filename]);
    }
    records.push({platform,target,qualified_os:floor,abi,...(abi==="glibc"?{build_os:"Debian 12",build_glibc:"2.36"}:{}),executable:{filename:rawName,sha256:r.executable.sha256},
      archive:r.archive,npm_platform:r.npm_platform,skill:r.skill.files});
  }
  // No path is published until all six builders' identities and bytes agree.
  mkdirSync(output);
  for(const [src,name] of plan) copyFileSync(src,join(output,name));
  const brew=join(output,"autoreview.rb");
  writeFileSync(brew,formula(version,Object.fromEntries(records.map(r=>[r.platform,r.archive]))));
  const manifest={schema_version:1,repository:"openclaw/autoreview",version,tag:"v"+version,
    source_revision:revision,lock_sha256:lockSha,qualification:{run_id:process.env.GITHUB_RUN_ID,attempt:process.env.GITHUB_RUN_ATTEMPT},crate,npm_wrapper:wrapper,homebrew:desc(brew),targets:records};
  writeFileSync(join(output,"release-manifest.json"),JSON.stringify(manifest,null,2)+"\n");
  verify(output,revision,version);
  return manifest;
}
export function verify(dir,revision,version) {
  const m=JSON.parse(readFileSync(join(dir,"release-manifest.json")));
  assert.deepEqual([m.schema_version,m.repository,m.source_revision,m.version,m.tag],[1,"openclaw/autoreview",revision,version,"v"+version]);
  assert.match(m.lock_sha256,/^[a-f0-9]{64}$/);
  assert.equal(m.targets.length,targets.length);
  validateDescriptor(dir,m.crate,"openclaw-autoreview-"+version+".crate");
  validateDescriptor(dir,m.npm_wrapper,"openclaw-autoreview-"+version+".tgz");
  const brew=validateDescriptor(dir,m.homebrew,"autoreview.rb");
  for(const [i,[,platform,target,floor,abi]] of targets.entries()) {
    const r=m.targets[i];
    assert.deepEqual([r.platform,r.target,r.qualified_os,r.abi],[platform,target,floor,abi]);
    if(abi==="glibc") assert.deepEqual([r.build_os,r.build_glibc],["Debian 12","2.36"]);
    const prefix="autoreview-"+version+"-"+platform;
    validateDescriptor(dir,r.executable,prefix+(platform.startsWith("win32")?".exe":""));
    validateDescriptor(dir,r.archive,prefix+".tar.gz");
    validateDescriptor(dir,r.npm_platform,"openclaw-autoreview-"+platform+"-"+version+".tgz");
    const exe=platform.startsWith("win32")?"scripts/autoreview.exe":"scripts/autoreview";
    assert.deepEqual(Object.keys(r.skill).sort(),[...skillFiles,exe].sort());
    assert.equal(r.skill[exe],r.executable.sha256);
    for(const path of skillFiles) assert.equal(r.skill[path],m.targets[0].skill[path]);
  }
  const wrapper=join(dir,m.npm_wrapper.filename);
  assert.deepEqual(members(wrapper).sort(),["package/autoreview.cjs","package/package.json","package/LICENSE"].sort());
  const npm=JSON.parse(member(wrapper,"package/package.json"));
  assert.deepEqual([npm.name,npm.version,npm.bin.autoreview,npm.optionalDependencies],["@openclaw/autoreview",version,
    "autoreview.cjs",Object.fromEntries(targets.map(([,p])=>["@openclaw/autoreview-"+p,version]))]);
  const crate=join(dir,m.crate.filename), prefix="openclaw-autoreview-"+version+"/";
  const vcs=JSON.parse(member(crate,prefix+".cargo_vcs_info.json"));
  assert.equal(vcs.git.sha1,revision);assert.notEqual(vcs.git.dirty,true);
  assert.equal(byteSha(member(crate,prefix+"Cargo.lock")),m.lock_sha256);
  assert.equal(byteSha(member(crate,prefix+"skills/autoreview/SKILL.md")),m.targets[0].skill["SKILL.md"]);
  for(const r of m.targets) checkArchive(dir,r,version,revision);
  const canonicalBrew=formula(version,Object.fromEntries(m.targets.map(r=>[r.platform,r.archive])));
  assert.ok(readFileSync(brew).equals(Buffer.from(canonicalBrew)),
    "Homebrew formula does not match the verified release archives");
  const allowed=new Set(["release-manifest.json",m.crate.filename,m.npm_wrapper.filename,m.homebrew.filename,
    ...m.targets.flatMap(r=>[r.archive.filename,r.npm_platform.filename,r.executable.filename])]);
  for(const metadata of ["ci-provenance.jsonl","ci-manifest.json","release-manifest.sigstore.json",...(m.git_tag_object?["windows-desktop-qualification.json"]:[])]) {
    if (existsSync(join(dir,metadata))) {assert.ok(lstatSync(join(dir,metadata)).isFile());allowed.add(metadata);}
  }
  assert.deepEqual(readdirSync(dir).sort(),[...allowed].sort(),"unexpected release file");
  if(m.git_tag_object) {
    assert.match(m.git_tag_object,/^[a-f0-9]{40}$/);
    const original = JSON.parse(readFileSync(join(dir,"ci-manifest.json")));
    assert.equal(original.git_tag_object,undefined);
    assert.equal(original.desktop_qualification,undefined);
    const binding=m.desktop_qualification;
    assert.deepEqual(Object.keys(binding).sort(),["filename","sha256"].sort());
    const receipt=JSON.parse(readFileSync(validateDescriptor(dir,binding,"windows-desktop-qualification.json")));
    verifyDesktopReceipt(receipt,m,undefined,dir);
    assert.equal(receipt.ci_provenance_sha256,sha(join(dir,"ci-provenance.jsonl")));
    assert.deepEqual(m,{...original,git_tag_object:m.git_tag_object,ci_manifest_sha256:sha(join(dir,"ci-manifest.json")),desktop_qualification:binding});
  }
  return m;
}
export function bindTag(dir,revision,version,tagObject,run,attempt,receiptFile,artifactId,releaseRun,releaseAttempt) {
  const m=verify(dir,revision,version);
  assert.equal(m.git_tag_object,undefined,"release candidate already bound");
  assert.match(tagObject,/^[a-f0-9]{40}$/);
  assert.match(artifactId,/^[1-9][0-9]*$/);
  assert.deepEqual(m.qualification,{run_id:run,attempt});
  const file=join(dir,"release-manifest.json"), original=join(dir,"ci-manifest.json");
  const release={run_id:releaseRun,attempt:releaseAttempt};
  const bound={...m,git_tag_object:tagObject,ci_manifest_sha256:sha(file)};
  const receipt=JSON.parse(readFileSync(receiptFile));
  verifyDesktopReceipt(receipt,bound,release,dir);
  assert.equal(receipt.ci_provenance_sha256,sha(join(dir,"ci-provenance.jsonl")));
  // Preserve the exact attested bytes. Desktop admission is a release claim only.
  copyFileSync(file,original);
  const destination=join(dir,"windows-desktop-qualification.json");
  writeFileSync(destination,publicDesktopReceipt(receipt));
  bound.desktop_qualification=desc(destination);
  writeFileSync(file,JSON.stringify(bound,null,2)+"\n");
  return verify(dir,revision,version);
}
export function verifyRelease(dir,revision,version,tagObject,receiptFile,artifactId,run,attempt) {
  const m=verify(dir,revision,version);
  assert.equal(m.git_tag_object,tagObject);
  assert.match(artifactId,/^[1-9][0-9]*$/);
  const receipt=JSON.parse(readFileSync(receiptFile));
  verifyDesktopReceipt(receipt,m,{run_id:run,attempt},dir);
  assert.equal(byteSha(publicDesktopReceipt(receipt)),m.desktop_qualification.sha256);
  return m;
}
if(process.argv[1] && import.meta.url===pathToFileURL(resolve(process.argv[1])).href) {
  const [operation,dir,...args]=process.argv.slice(2);
  if(operation==="assemble") assemble(dir,...args);
  else if(operation==="verify") verify(dir,...args);
  else if(operation==="bind-tag") bindTag(dir,...args);
  else if(operation==="verify-release") verifyRelease(dir,...args);
  else throw Error("expected assemble, verify, bind-tag or verify-release");
}
