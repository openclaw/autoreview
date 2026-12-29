import assert from "node:assert/strict";
import {execFileSync, spawnSync} from "node:child_process";
import {mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync} from "node:fs";
import {release, tmpdir} from "node:os";
import {join} from "node:path";

const [nativeArg, engine, reviewerArg, model] = process.argv.slice(2);
const archiveSha256 = process.env.AUTOREVIEW_HOSTED_ARCHIVE_SHA256;
assert.ok(nativeArg && ["codex","claude","pi","openclaw","amp"].includes(engine) && reviewerArg && model,
  "expected native binary, engine, installed reviewer binary and hosted model");
if (archiveSha256 !== undefined) assert.match(archiveSha256, /^[a-f0-9]{64}$/);
if (["amp","openclaw"].includes(engine)) assert.notEqual(process.platform,"win32","this direct engine needs a POSIX host");
const binary = realpathSync(nativeArg), cli = realpathSync(reviewerArg);
const root = mkdtempSync(join(tmpdir(),"autoreview-hosted-"));
try {
  const repo = join(root,"repo"), home = join(root,"home");
  mkdirSync(repo); mkdirSync(home);
  const baseEnv = Object.fromEntries(Object.entries(process.env).filter(([k]) =>
    ["path","systemroot","windir","tmp","temp","tmpdir","lang"].includes(k.toLowerCase())));
  const gitConfig = join(home,".gitconfig");
  writeFileSync(gitConfig,"");
  Object.assign(baseEnv,{HOME:home,USERPROFILE:home,GIT_CONFIG_NOSYSTEM:"1",GIT_CONFIG_GLOBAL:gitConfig});
  const git = (...args) => execFileSync("git",["-c","user.name=Fixture","-c","user.email=fixture@example.invalid",
    "-c","commit.gpgSign=false","-c","core.autocrlf=false",...args],{cwd:repo,env:baseEnv,stdio:"pipe"});
  git("init","--quiet","--template=");
  const source = "export function discounted(total) {\n  // Orders of exactly 100 qualify.\n  return total >= 100;\n}\n";
  writeFileSync(join(repo,"discount.js"),source);
  git("add","--","discount.js"); git("commit","-qm","include the threshold");
  writeFileSync(join(repo,"discount.js"),source.replace(">= 100","> 100"));
  git("commit","-qam","change discount calculation");
  const env = {...baseEnv};
  const key = {codex:"CODEX_API_KEY",claude:"ANTHROPIC_API_KEY",pi:"OPENAI_API_KEY",openclaw:"OPENAI_API_KEY",amp:"AMP_API_KEY"}[engine];
  env[key] = process.env[key] || (engine === "codex" ? process.env.OPENAI_API_KEY : "");
  assert.ok(env[key],"selected engine needs an explicit API identity for this hosted fixture");
  const report = join(root,"report.json"), status = join(root,"status.json");
  const engineTimeoutSeconds = 90;
  // OpenClaw's two config reads and inference each own an engine timeout. The outer
  // guard also covers its version and help probes (45s) and capture and cleanup (15s).
  const watchdogMs = (3 * engineTimeoutSeconds + 45 + 15) * 1000;
  const args = ["--mode","commit","--commit","HEAD","--engine",engine,"--"+engine+"-bin",cli,
    "--model",model,"--max-prompt-bytes","12000","--max-review-passes","1","--engine-timeout-seconds",String(engineTimeoutSeconds),
    "--max-priority","P3","--expect-findings","--json-output",report,"--status-output",status];
  if (engine === "openclaw") {
    assert.ok(model.startsWith("openai/"),"hosted OpenClaw fixture uses the selected OpenAI identity");
    const config = join(home,"openclaw.json");
    writeFileSync(config,JSON.stringify({agents:{defaults:{model:{primary:model}}},tools:{allow:["read"]}}));
    Object.assign(env,{OPENCLAW_HOME:home, OPENCLAW_STATE_DIR:join(home,"state")});
    args.push("--openclaw-config",config);
  }
  if (engine === "codex") args.push("--codex-no-fallback");
  if (engine === "claude") args.push("--no-tools","--no-web-search");
  const start = performance.now();
  const run = spawnSync(binary,args,{cwd:repo,env,stdio:["ignore","pipe","pipe"],timeout:watchdogMs});
  if (run.error) {
    const elapsedMs = Math.round(performance.now()-start);
    throw Error(`hosted ${engine} did not complete: ${run.error.code} after ${elapsedMs} ms`);
  }
  // Print only the selected identity, sanitized terminal facts and the expected
  // fixture location. Keep provider text and environment out of the receipt.
  let terminal;
  try {terminal = JSON.parse(readFileSync(status));} catch {throw Error("hosted native review did not publish a status, exit " + run.status);}
  if (run.status !== 0) {
    const cleanupFailed = engine === "openclaw" && run.stderr.toString().split(/\r?\n/)
      .includes("OpenClaw could not finish cleanup after the review");
    const incompleteReasons = terminal.status === "incomplete" && Array.isArray(terminal.incomplete_reasons)
      ? ["provider_incomplete", "scope_rejected_findings", "attribution_rejected_findings", "missing_required_findings"]
        .filter(reason => terminal.incomplete_reasons.includes(reason))
      : [];
    throw Error(`hosted ${engine}: exit ${run.status}, status ${terminal.status}, reason ${terminal.reason}` +
      `, reviewer exit ${terminal.reviewer_exit_code}, timed out ${terminal.timed_out}` +
      (incompleteReasons.length ? `, incomplete reasons ${incompleteReasons.join(", ")}` : "") +
      (cleanupFailed ? ", OpenClaw cleanup failed" : ""));
  }
  assert.equal(terminal.status,"findings"); assert.equal(terminal.report_produced,true);
  if (engine === "openclaw") assert.deepEqual(terminal.effective_models,[model]);
  const result = JSON.parse(readFileSync(report));
  assert.ok(result.findings.some(f => f.code_location.file_path === "discount.js" && f.code_location.line === 3),
    "the hosted reviewer missed the seeded regression at discount.js:3");
  const build = JSON.parse(execFileSync(binary, ["--build-info"], {env:baseEnv,encoding:"utf8",stdio:["ignore","pipe","pipe"]}));
  console.log(JSON.stringify({engine,model,platform:process.platform,arch:process.arch,os_release:release(),
    target:build.target,source_revision:build.source_revision,executable_sha256:build.executable_sha256,version:execFileSync(cli,["--version"],{env:baseEnv,encoding:"utf8",stdio:["ignore","pipe","pipe"]}).trim(),
    ...(archiveSha256 === undefined ? {} : {archive_sha256:archiveSha256}),
    status:terminal.status,location:"discount.js:3",elapsed_ms:Math.round(performance.now()-start)}));
} finally {rmSync(root,{force:true,recursive:true});}
