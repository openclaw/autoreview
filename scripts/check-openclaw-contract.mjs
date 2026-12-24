import assert from "node:assert/strict";
import {execFileSync, spawnSync} from "node:child_process";
import {chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join, resolve} from "node:path";

const binary = resolve(process.argv[2]);
const root = mkdtempSync(join(tmpdir(),"autoreview-config-"));
try {
  const repo = join(root,"repo"), config = join(root,"openclaw.json5"), included = join(root,"tools.json5");
  const cli = join(root,"vendor.mjs"), result = join(root,"report"), status = join(root,"status"), received = join(root,"received");
  mkdirSync(repo);
  const env = {PATH:process.env.PATH, HOME:root, GIT_CONFIG_NOSYSTEM:"1", GIT_CONFIG_GLOBAL:"/dev/null",
    FIXTURE_CONFIG:config, FIXTURE_INCLUDE:included, FIXTURE_RECEIVED:received,
    GOOGLE_APPLICATION_CREDENTIALS:"repo-relative-provider-settings.json"};
  const git = (...args) => execFileSync("git",["-c","user.email=fixture@example.invalid","-c","user.name=Fixture",
    "-c","commit.gpgSign=false",...args],{cwd:repo,env,stdio:"pipe"});
  git("init","--quiet","--template=");
  writeFileSync(join(repo,"source.js"),"export const greeting = 'hello';\n");
  git("add","source.js"); git("commit","-qm","initial greeting");
  writeFileSync(config,"{tools: {$include:'tools.json5'}}");
  writeFileSync(included,"{allow:['read']}");
  const fake = `
import assert from "node:assert/strict";
import fs from "node:fs";
const a=process.argv.slice(2), scenario=process.env.FIXTURE_CASE;
assert.equal(process.env.GOOGLE_APPLICATION_CREDENTIALS,undefined);
if (a[0] === "--version") console.log("OpenClaw fixture");
else if (a[0] === "config" && a[1] === "file") console.log(JSON.stringify({path:process.env.FIXTURE_CONFIG}));
else if (a[0] === "config" && a[1] === "get") {
  const message=scenario==="prep-fail" ? "Configuration is unreadable" : "Config path is valid but unset: "+a[2]+". Default applies.";
  console.log(JSON.stringify({ok:false,error:{type:"cli_error",message}}));
  process.exitCode=1;
} else if (a.includes("--help")) console.log("--message-file --config-override --cwd --model --thinking --json --code-mode");
else {
  const arg=(k)=>a[a.indexOf(k)+1];
  assert.equal(arg("--message-file"),"-");
  assert.equal(arg("--config"),process.env.FIXTURE_CONFIG);
  assert.deepEqual(JSON.parse(arg("--config-override")).tools.deny,["*"]);
  assert.equal(arg("--cwd"),process.cwd());
  assert.ok(!a.some(v=>v.includes("const greeting")));
  const prompt=fs.readFileSync(0,"utf8");
  assert.ok(prompt.includes("const greeting"));
  fs.writeFileSync(process.env.FIXTURE_RECEIVED,"yes");
  if (scenario==="timeout") { assert.equal(arg("--timeout"),"2"); await new Promise(r=>setTimeout(r,4000)); }
  else assert.ok(!a.includes("--timeout"));
  if (scenario==="signal") process.kill(process.pid,"SIGTERM");
  if (scenario==="changed") fs.writeFileSync(process.env.FIXTURE_INCLUDE,"{}");
  const report={findings:[],overall_correctness:"patch is correct",overall_explanation:"No defects in scope.",overall_confidence:1,review_completion:"complete"};
  console.log(JSON.stringify({ok:true,status:"ok",provider:"fixture",model:"reviewer",
    final:String.fromCharCode(96).repeat(3)+"json\\n"+JSON.stringify(report)+"\\n"+String.fromCharCode(96).repeat(3)}));
}
`;
  writeFileSync(cli,"#!"+realpathSync(process.execPath)+"\n"+fake);
  chmodSync(cli,0o755);
  const args=["--mode","commit","--engine","openclaw","--openclaw-bin",cli,"--model","fixture/reviewer",
    "--status-output",status,"--json-output",result];
  const run=(kind,extra=[])=>spawnSync(binary,[...args,...extra],{cwd:repo,
    env:{...env,FIXTURE_CASE:kind,...(kind==="timeout"?{AUTOREVIEW_ENGINE_TIMEOUT_SECONDS:"1.75"}:{})},
    timeout:20000,encoding:"utf8"});
  assert.equal(run("dry",["--dry-run"]).status,0);
  assert.ok(!existsSync(received) && !existsSync(status));
  let invocation = run("clean");
  assert.equal(invocation.status,0,invocation.stderr);
  assert.deepEqual(JSON.parse(readFileSync(status)).effective_models,["fixture/reviewer"]);
  const prior = readFileSync(result);
  for (const [kind,reason,code] of [["timeout","engine_failed",124],["signal","engine_failed",-15],["changed","configuration_changed",null]]) {
    invocation=run(kind);
    assert.equal(invocation.status,1,invocation.stderr);
    const terminal=JSON.parse(readFileSync(status));
    assert.equal(terminal.reason,reason);
    assert.equal(terminal.reviewer_exit_code,code);
    assert.equal(terminal.timed_out,kind==="timeout");
    assert.deepEqual(readFileSync(result),prior);
  }
  invocation=run("prep-fail");
  assert.equal(invocation.status,1);
  assert.ok(!existsSync(status));
  assert.deepEqual(readFileSync(result),prior);
  console.log("direct OpenClaw configuration, completion and failure contracts passed");
} finally {rmSync(root,{recursive:true,force:true});}
