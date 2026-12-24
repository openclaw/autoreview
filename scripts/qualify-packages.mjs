import {installWrapper} from "./check-npm-install.mjs";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

// Qualify exactly the host-native bytes already built and tested by CI.
// Keep platform packages independent of live registries and install scripts.
const platforms = ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64", "win32-arm64", "win32-x64"];
const platform = `${process.platform}-${process.arch}`;
assert(platforms.includes(platform), `unqualified platform: ${platform}`);
const root = fileURLToPath(new URL("../", import.meta.url));
const [input, output, vendor, git] = process.argv.slice(2);
assert(input && output, "expected an executable and a new output directory");
const native = resolve(input);
const destination = resolve(output);
assert(!existsSync(destination), "output directory already exists");
const exec = (cmd, args, cwd, env = process.env) =>
  execFileSync(cmd, args, { cwd, env, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] });
const info = JSON.parse(exec(native, ["--build-info"], root));
assert.equal(info.os, { linux: "linux", darwin: "macos", win32: "windows" }[process.platform]);
assert.equal(info.arch, { arm64: "aarch64", x64: "x86_64" }[process.arch]);
const version = info.version;
assert.match(version, /^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$/);
const sha = (path) => createHash("sha256").update(readFileSync(path)).digest("hex");
assert.equal(sha(native), info.executable_sha256);
const commit = exec("git", ["rev-parse", "HEAD"], root).trim();
if (process.env.GITHUB_ACTIONS === "true") assert.equal(info.source_revision, commit);
const work = mkdtempSync(join(tmpdir(), "autoreview-pack-"));
mkdirSync(destination, { recursive: true });


function npm(args, cwd) {
  const env = { ...process.env, npm_config_cache: join(work, "npm-cache") };
  if (process.platform === "win32") {
    const npmCli = join(process.execPath, "..", "node_modules", "npm", "bin", "npm-cli.js");
    return exec(process.execPath, [npmCli, ...args], cwd, env);
  }
  return exec("npm", args, cwd, env);
}
const manifest = (dir, data) => writeFileSync(join(dir, "package.json"), JSON.stringify(data, null, 2) + "\n");
const common = {version, license: "MIT", repository: "https://github.com/openclaw/autoreview.git"};
const packed = (dir) => {
  const result = JSON.parse(npm(["pack", "--json", "--ignore-scripts", "--pack-destination", destination], dir));
  return join(destination, basename(result[0].filename));
};

try {
  const exe = process.platform === "win32" ? "autoreview.exe" : "autoreview";
  const archive = join(destination, `autoreview-${version}-${platform}.tar.gz`);
  const dist = join(work, "native");
  mkdirSync(dist);
  for (const name of ["LICENSE", "README.md", "SPEC.md"]) copyFileSync(join(root, name), join(dist, name));
  copyFileSync(native, join(dist, exe));
  chmodSync(join(dist, exe), 0o755);
  const skillDir = join(dist,"skills","autoreview");
  exec(native,["skill","export","--dir",skillDir],work);
  const skill = JSON.parse(exec(native,["skill","verify","--dir",skillDir],work));
  assert.equal(skill.build.executable_sha256,info.executable_sha256);
  // Git Bash can put GNU tar first on Windows; its remote-archive syntax
  // treats drive letters as hosts. Select the Windows archive utility there.
  const tar = process.platform === "win32" ? join(process.env.SystemRoot, "System32", "tar.exe") : "tar";
  exec(tar, ["-czf", archive, "-C", dist, exe, "LICENSE", "README.md", "SPEC.md", "skills"], work);
  const unpack = join(work, "unpack");
  mkdirSync(unpack);
  exec(tar, ["-xzf", archive, "-C", unpack], work);
  assert.equal(sha(join(unpack, exe)), info.executable_sha256);
  const unpackedSkill = join(unpack,"skills","autoreview");
  assert.deepEqual(JSON.parse(exec(join(unpack,exe),["skill","verify","--dir",unpackedSkill],unpack)),skill);
  assert.equal(exec(join(unpackedSkill,skill.entrypoint),["--version"],unpack).trim(),"autoreview source-sha256:"+info.executable_sha256);
  if (process.platform==="win32") {
    const ps1=join(unpackedSkill,"scripts/autoreview.ps1");
    assert.equal(exec("pwsh",["-NoProfile","-File",ps1,"--version"],unpack).trim(),"autoreview source-sha256:"+info.executable_sha256);
    const pipeline = "'{\"findings\":[]}' | & $env:AUTOREVIEW_TEST_ENTRY decode-result";
    for (const entry of [ps1,join(unpackedSkill,skill.entrypoint)]) {
      const decoded=exec("pwsh",["-NoProfile","-Command",pipeline],unpack,{...process.env,AUTOREVIEW_TEST_ENTRY:entry});
      assert.deepEqual(JSON.parse(decoded),{findings:[]});
    }
    assert.throws(()=>execFileSync("pwsh",["-NoProfile","-File",ps1,"--unsupported"],{cwd:unpack,stdio:"ignore"}),e=>e.status===1);
  }
  const expected = "autoreview source-sha256:" + info.executable_sha256;
  assert.equal(exec(join(unpack, exe), ["--version"], unpack).trim(), expected);

  const wrapper = join(work, "wrapper"), arch = join(work, "arch");
  mkdirSync(wrapper);
  mkdirSync(join(arch, "bin"), { recursive: true });
  copyFileSync(join(root, "packaging/npm/autoreview.cjs"), join(wrapper, "autoreview.cjs"));
  chmodSync(join(wrapper, "autoreview.cjs"), 0o755);
  copyFileSync(join(dist, exe), join(arch, "bin", exe));
  chmodSync(join(arch, "bin", exe), 0o755);
  for (const dir of [wrapper, arch]) copyFileSync(join(root, "LICENSE"), join(dir, "LICENSE"));
  const prefix = "@openclaw/autoreview-";
  const platformManifest={...common,name:prefix+platform,os:[process.platform],cpu:[process.arch],
    ...(process.platform==="linux"?{libc:["glibc"]}:{}),files:["bin","LICENSE"]};
  const wrapperManifest={...common,name:"@openclaw/autoreview",bin:{autoreview:"autoreview.cjs"},
    files:["autoreview.cjs","LICENSE"],optionalDependencies:Object.fromEntries(platforms.map(p=>[prefix+p,version]))};
  manifest(arch,platformManifest);
  manifest(wrapper,wrapperManifest);

  const platformTar = packed(arch), wrapperTar = packed(wrapper);
  const unpackedManifest=file=>JSON.parse(exec(tar,["-xzOf",file,"package/package.json"],work));
  const packedHost=unpackedManifest(platformTar), packedWrapper=unpackedManifest(wrapperTar);
  assert.equal(packedHost.name,prefix+platform);
  assert.equal(packedHost.version,version);
  assert.deepEqual(packedHost.os,[process.platform]);assert.deepEqual(packedHost.cpu,[process.arch]);
  assert.deepEqual(packedHost.libc,process.platform==="linux"?["glibc"]:undefined);
  assert.deepEqual(packedWrapper.optionalDependencies,wrapperManifest.optionalDependencies);
  const consumer = join(work, "consumer");
  const launcher = await installWrapper({consumer,cache:join(work,"install-cache"),wrapper:packedWrapper,platform:packedHost,
    artifacts:{wrapper:wrapperTar,platform:platformTar,digest:info.executable_sha256},runDir:work});
  assert.throws(() => execFileSync(process.execPath,[launcher,"--unsupported"],{cwd:consumer,stdio:"ignore"}),e=>e.status===1);
  const installedPlatform=join(consumer,"node_modules","@openclaw","autoreview-"+platform,"package.json");
  const original=readFileSync(installedPlatform);
  writeFileSync(installedPlatform,JSON.stringify({...platformManifest,version:"0.0.0-mismatch"}));
  assert.throws(()=>execFileSync(process.execPath,[launcher,"--version"],{cwd:consumer,stdio:"pipe"}),
    e=>e.status===1 && e.stderr.toString().includes("matching "+prefix+platform));
  writeFileSync(installedPlatform,original);
  const crate = `openclaw-autoreview-${version}`;
  const crateName = crate + ".crate";
  const cratePath = join(destination, crateName);
  copyFileSync(join(root, "target", "package", crateName), cratePath);
  exec(tar, ["-xzf", cratePath, "-C", work], work);
  const vcs = JSON.parse(readFileSync(join(work, crate, ".cargo_vcs_info.json")));
  assert.equal(vcs.git.sha1, commit, "crate and checkout have different source revisions");
  assert.notEqual(vcs.git.dirty, true, "rebuild the qualification crate from committed sources");
  const installed = join(work, "cargo-install");
  // Exercise the packaged source outside Git, with its published lockfile and
  // no registry access. Each target has already populated its Cargo cache.
  const installTarget = join(work, "cargo-target");
  if (process.env.GITHUB_ACTIONS === "true" && process.env.RUNNER_ENVIRONMENT === "github-hosted") {
    const intermediate = join(process.env.RUNNER_TEMP, "autoreview-cargo-intermediates");
    assert.equal(process.env.CARGO_BUILD_BUILD_DIR, intermediate);
    // Force Cargo to compile the archive's own crate and build script. Only
    // locked dependencies can be reused from earlier builds on this runner.
    exec("cargo", ["clean", "--release", "-p", "openclaw-autoreview", "--target-dir", installTarget], join(work,crate));
  }
  exec("cargo", ["install", "--offline", "--locked", "--path", join(work, crate), "--root", installed, "--target-dir", installTarget], work);
  assert.equal(sha(native),info.executable_sha256,"packaged Cargo install changed the qualification input");
  const installedExe = join(installed, "bin", exe);
  const installedInfo = JSON.parse(exec(installedExe, ["--build-info"], installed));
  assert.equal(installedInfo.version, version);
  assert.equal(installedInfo.source_revision, commit);
  assert.equal(installedInfo.target, info.target);
  assert.equal(installedInfo.executable_sha256, sha(installedExe));
  const cargoSkill=join(work,"cargo installed skill");
  exec(installedExe,["skill","export","--dir",cargoSkill],work);
  const cargoReceipt=JSON.parse(exec(installedExe,["skill","verify","--dir",cargoSkill],work));
  assert.deepEqual(cargoReceipt.build,installedInfo);
  if (vendor && git) {
    const smoke=join(root,"scripts/check-native-review.mjs");
    for (const entry of [installedExe,launcher,join(unpackedSkill,skill.entrypoint)]) {
      console.log(basename(entry)+": "+exec(process.execPath,[smoke,"--installed-smoke",entry,vendor,git],work).trim());
    }
  }
  const captureArgs = ["capture", "--commit", commit, "--path", "LICENSE"];
  assert.deepEqual(JSON.parse(exec(installedExe, captureArgs, root)), JSON.parse(exec(native, captureArgs, root)));
  // A separate package on each runner can carry toolchain-specific Cargo metadata.
  // Only the designated release builder may promote a crate or the common npm wrapper.
  const artifacts = [archive, platformTar, wrapperTar, join(destination, crateName)];
  copyFileSync(native, join(destination, exe));
  artifacts.push(join(destination, exe));
  const descriptor = file=>({filename:basename(file),sha256:sha(file)});
  const qualification = join(destination,"qualification.json");
  writeFileSync(qualification,JSON.stringify({schema_version:1,source_revision:commit,version,platform,target:info.target,
    lock_sha256:sha(join(root,"Cargo.lock")),executable:descriptor(join(destination,exe)),
    archive:descriptor(archive),npm_platform:descriptor(platformTar),npm_wrapper:descriptor(wrapperTar),
    crate:descriptor(cratePath),skill},null,2)+"\n");
  artifacts.push(qualification);
  writeFileSync(join(destination, "SHA256SUMS"), artifacts.map((file)=>sha(file)+"  "+basename(file)).join("\n")+"\n");
  console.log(`qualified ${platform}: native archive, offline npm exec, and installed Cargo package ${version} from ${commit}`);
} finally {
  rmSync(work, { recursive: true, force: true });
}
