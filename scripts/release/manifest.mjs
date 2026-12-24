import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {createHash} from "node:crypto";
import {basename,join,resolve} from "node:path";
import {pathToFileURL} from "node:url";
import {copyFileSync,existsSync,lstatSync,mkdirSync,readdirSync,readFileSync,writeFileSync} from "node:fs";
import {formula} from "../../packaging/homebrew/formula.mjs";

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
  return execFileSync("tar",["-tzf",file],{encoding:"utf8",maxBuffer:1024*1024}).trim().split("\n").map(s=>s.trimEnd());
}
function member(file,name) {
  return execFileSync("tar",["-xzOf",file,name],{maxBuffer:64*1024*1024});
}
const byteSha=b=>createHash("sha256").update(b).digest("hex");
function checkArchive(dir,r,version,revision) {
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
  assert.deepEqual(members(nativePkg).sort(),["package/bin/"+exe,"package/package.json","package/LICENSE"].sort());
  assert.equal(byteSha(member(nativePkg,"package/bin/"+exe)),r.executable.sha256);
  const meta=JSON.parse(member(nativePkg,"package/package.json"));
  const [os,arch]=r.platform.split("-");
  assert.deepEqual([meta.name,meta.version,meta.os,meta.cpu,meta.libc],["@openclaw/autoreview-"+r.platform,version,[os],[arch],os==="linux"?["glibc"]:undefined]);
}
export function assemble(input,output,revision,version,lockSha) {
  assert.match(revision,/^[0-9a-f]{40}$/);
  assert.match(version,/^\d+\.\d+\.\d+(?:-[a-zA-Z0-9.-]+)?$/);
  assert.match(lockSha,/^[a-f0-9]{64}$/);
  const plan=[], records=[];
  let crate,wrapper,instructions,powershell;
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
    assert.deepEqual([r.skill.schema_version,r.skill.entrypoint,r.skill.build.version,r.skill.build.target,r.skill.build.source_revision,
      r.skill.build.executable_sha256,r.skill.files[r.skill.entrypoint]],
      [1,"scripts/"+exeName,version,target,revision,r.executable.sha256,r.executable.sha256]);
    for(const [key,prior] of [["SKILL.md",instructions],["scripts/autoreview.ps1",powershell]]) {
      assert.match(r.skill.files[key],/^[a-f0-9]{64}$/);
      if(prior) assert.equal(r.skill.files[key],prior,"skill text differs between targets");
    }
    instructions=r.skill.files["SKILL.md"];powershell=r.skill.files["scripts/autoreview.ps1"];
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
  validateDescriptor(dir,m.homebrew,"autoreview.rb");
  for(const [i,[,platform,target,floor,abi]] of targets.entries()) {
    const r=m.targets[i];
    assert.deepEqual([r.platform,r.target,r.qualified_os,r.abi],[platform,target,floor,abi]);
    if(abi==="glibc") assert.deepEqual([r.build_os,r.build_glibc],["Debian 12","2.36"]);
    const prefix="autoreview-"+version+"-"+platform;
    validateDescriptor(dir,r.executable,prefix+(platform.startsWith("win32")?".exe":""));
    validateDescriptor(dir,r.archive,prefix+".tar.gz");
    validateDescriptor(dir,r.npm_platform,"openclaw-autoreview-"+platform+"-"+version+".tgz");
    const exe=platform.startsWith("win32")?"scripts/autoreview.exe":"scripts/autoreview";
    assert.deepEqual(Object.keys(r.skill).sort(),["SKILL.md",exe,"scripts/autoreview.ps1"].sort());
    assert.equal(r.skill[exe],r.executable.sha256);
    for(const path of ["SKILL.md","scripts/autoreview.ps1"]) assert.equal(r.skill[path],m.targets[0].skill[path]);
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
  const allowed=new Set(["release-manifest.json",m.crate.filename,m.npm_wrapper.filename,m.homebrew.filename,
    ...m.targets.flatMap(r=>[r.archive.filename,r.npm_platform.filename,r.executable.filename])]);
  for(const metadata of ["ci-provenance.jsonl","ci-manifest.json","release-manifest.sigstore.json"]) {
    if (existsSync(join(dir,metadata))) {assert.ok(lstatSync(join(dir,metadata)).isFile());allowed.add(metadata);}
  }
  assert.deepEqual(readdirSync(dir).sort(),[...allowed].sort(),"unexpected release file");
  if(m.git_tag_object) {
    assert.match(m.git_tag_object,/^[a-f0-9]{40}$/);
    const original = JSON.parse(readFileSync(join(dir,"ci-manifest.json")));
    assert.deepEqual(m,{...original,git_tag_object:m.git_tag_object,ci_manifest_sha256:sha(join(dir,"ci-manifest.json"))});
  }
  return m;
}
if(process.argv[1] && import.meta.url===pathToFileURL(resolve(process.argv[1])).href) {
  const [operation,dir,...args]=process.argv.slice(2);
  if(operation==="assemble") assemble(dir,...args);
  else if(operation==="verify") verify(dir,...args);
  else if(operation==="bind-tag") {
    const [revision,version,tagObject,run,attempt]=args, m=verify(dir,revision,version);
    assert.match(tagObject,/^[a-f0-9]{40}$/);assert.deepEqual(m.qualification,{run_id:run,attempt});
    const file=join(dir,"release-manifest.json"), original=join(dir,"ci-manifest.json");
    copyFileSync(file,original);
    writeFileSync(file,JSON.stringify({...m,git_tag_object:tagObject,ci_manifest_sha256:sha(original)},null,2)+"\n");
  }
  else throw Error("expected assemble or verify");
}
