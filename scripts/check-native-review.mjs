import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { basename, delimiter, join } from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";
import { performance } from "node:perf_hooks";

const [nativeArg, vendorArg, gitArg, oracleArg] = process.argv.slice(2);
assert.ok(nativeArg && vendorArg && gitArg, "expected native, Codex and Git binary paths");
const gitPath=process.platform==="win32" && !existsSync(gitArg) ? gitArg+".exe" : gitArg;
const native = realpathSync(nativeArg), vendor = realpathSync(vendorArg), git = realpathSync(gitPath);
const root = mkdtempSync(join(tmpdir(),"autoreview-native-"));
const repo = join(root,"repo"), bin = join(root,"bin"), behavior = join(root,"behavior");
const ready = join(root,"ready"), orphan = join(root,"orphan"), filename=join(repo,"discount.js");
const jsonPath=join(root,"report.json"), statusPath=join(root,"status.json");
const win=process.platform==="win32", suffix=win?".exe":"";
let requests=0, delivered=0, fixtureError, active;
const finding={title:"Restore the inclusive threshold",body:"An order of exactly 100 qualifies.",priority:"P2",confidence:1,
  category:"regression",code_location:{file_path:"discount.js",line:3},source_attribution:null};
const good={review_completion:"complete",findings:[],overall_correctness:"patch is correct",overall_explanation:"The selected threshold is inclusive.",overall_confidence:1};
const bad={...good,findings:[finding],overall_correctness:"patch is incorrect",overall_explanation:"The new threshold excludes an eligible order."};
const server=createServer(async(req,res)=>{
  try {
    if(req.method!=="POST" || req.url!=="/v1/responses"){res.writeHead(404).end();return;}
    assert.equal(req.headers.authorization,"Bearer fixture");
    let body=""; for await(const chunk of req){body+=chunk;assert.ok(body.length<4_000_000);}
    const input=JSON.stringify(JSON.parse(body).input);
    if (!input.includes("return total >= 100;")) throw Error("review prompt omitted committed source");
    requests++;
    const kind=readFileSync(behavior,"utf8");
    if (kind!=="clean") {assert.ok(input.includes("return total > 100;"),"review prompt omitted new source");delivered++;}
    if (kind==="mutation") writeFileSync(filename,"changed during review\n");
    let report=kind==="clean"?good:kind==="scope"?{...bad,findings:[{...finding,code_location:{file_path:"unchanged.js",line:1}}]}:bad;
    if (kind==="branch") {
      assert.ok(!input.includes("base branch only") && !input.includes("dirty working copy"),"branch prompt included changes outside its merge-base delta");
    }
    if (kind.startsWith("mixed")) {
      assert.ok(!input.includes("ignore-membership-sentinel") && !input.includes("line-ending-membership-sentinel"),"local evidence included an excluded or line-ending-only file");
      const identity=input.match(/record_id=([a-f0-9]{64})/)?.[1];
      const target=kind==="mixed-wrong" ? "working_tree" : "index";
      const sourceId=input.match(new RegExp(target+" source_id=([a-z0-9:]+)"))?.[1];
      assert.ok(identity && sourceId,"prompt omitted mixed source identities");
      const attributed={...finding,source_attribution:{record_id:identity,target,source_id:sourceId,side:"present",column:3,excerpt:"return total > 100;"}};
      report={...bad,findings:kind==="mixed"?[attributed,{...attributed,confidence:0.6,priority:"P3"}]:[attributed]};
    }
    const msg={type:"message",role:"assistant",id:"msg_review",content:[{type:"output_text",text:JSON.stringify(report)}]};
    const response={id:"resp_review",status:"completed"};
    res.writeHead(200,{"Content-Type":"text/event-stream"});
    for(const event of [{type:"response.created",response},{type:"response.output_item.done",item:msg},
      {type:"response.completed",response:{...response,output:[msg],usage:{input_tokens:10,output_tokens:20,total_tokens:30}}}]){
      res.write("event: "+event.type+"\ndata: "+JSON.stringify(event)+"\n\n");
    }
    res.end();
  }catch(e){fixtureError=e;res.writeHead(500).end();}
});

try {
  server.listen(0,"127.0.0.1"); await once(server,"listening");
  mkdirSync(repo);mkdirSync(bin);
  const shim=join(bin,"codex-fixture"+suffix);
  execFileSync("rustc",["--crate-name","review_fixture",fileURLToPath(new URL("./fixtures/native-review-cli.rs",import.meta.url)),"-o",shim],
    {env:{...process.env,TEST_CODEX:vendor,TEST_GIT:git,TEST_URL:"http://127.0.0.1:"+server.address().port+"/v1",
      TEST_BEHAVIOR:behavior,TEST_READY:ready,TEST_ORPHAN:orphan,TEST_DIAG:join(root,"vendor.log"),TEST_RSS:join(root,"rss")}});
  copyFileSync(shim,join(bin,"git"+suffix));
  // Keep the operator PATH free of interpreters even on Python-equipped CI hosts.
  for(const cmd of ["bwrap","sh","bash","uname"]) {
    const src=(process.env.PATH||"").split(delimiter).map(d=>join(d,cmd)).find(existsSync);
    if(!win && src) symlinkSync(realpathSync(src),join(bin,cmd));
  }
  const runGit=(...args)=>execFileSync(git,["-c","user.name=Fixture","-c","user.email=fixture@example.invalid",
    "-c","commit.gpgSign=false","-c","core.autocrlf=false",...args],{cwd:repo,stdio:"pipe"});
  runGit("init","--template="); const source="export function discounted(total) {\n  // Include exactly 100.\n  return total >= 100;\n}\n";
  writeFileSync(join(repo,"newline.js"),"// line-ending-membership-sentinel\n");
  writeFileSync(filename,source);runGit("add","--","discount.js","newline.js");runGit("commit","-qm","root");
  const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>["SystemRoot","SYSTEMROOT","WINDIR","TEMP","TMP","TMPDIR","LANG"].includes(k)));
  const home=join(root,"operator-home");
  mkdirSync(home);
  const ignore=join(home,"excluded-files");
  writeFileSync(ignore,"excluded.js\n");
  execFileSync(git,["config","--file",join(home,".gitconfig"),"core.excludesFile",ignore.replaceAll("\\","/")]);
  execFileSync(git,["config","--file",join(home,".gitconfig"),"core.autocrlf","true"]);
  Object.assign(env,{HOME:home,PATH:bin,CODEX_API_KEY:"fixture",AUTOREVIEW_UNRELATED_SECRET:"synthetic"});
  const review=async(kind,extra=[],interrupt=false,target=["--mode","commit","--commit","HEAD"])=>{
    writeFileSync(behavior,kind);rmSync(ready,{force:true});
    const consoleInterrupt=interrupt && win;
    const measured=["clean","findings"].includes(kind) && (win || existsSync("/usr/bin/time"));
    const exe=consoleInterrupt || (win && measured)?shim:measured?"/usr/bin/time":native;
    const measureArgs=win?["measure-native",native]:process.platform==="darwin"?["-l",native]:["-f","native_maxrss_kib=%M",native];
    const prefix=consoleInterrupt?["interrupt-console",native]:measured?measureArgs:[];
    const child=spawn(exe,[...prefix,...target,"--engine","codex","--codex-bin",shim,"--model","gpt-6.1-sol",
      "--max-priority","P3","--engine-timeout-seconds",kind==="timeout"?"2":"45","--json-output",jsonPath,"--status-output",statusPath,...extra],
      {cwd:repo,env,stdio:["ignore","pipe","pipe"]});
    active=child;
    let diagnostic=""; for(const stream of [child.stdout,child.stderr]) stream.on("data",b=>{diagnostic=(diagnostic+b).slice(-3000);});
    const ended=once(child,"close");
    if(interrupt && !win) {
      for(let i=0; i<400 && !existsSync(ready) && child.exitCode===null; i++) await delay(50);
      assert.ok(existsSync(ready),diagnostic); child.kill("SIGINT");
    }
    const [code]=await ended;active=null;
    if(code && !["mutation","scope","timeout","interrupt"].includes(kind)) {
      const log=existsSync(join(root,"vendor.log"))?readFileSync(join(root,"vendor.log"),"utf8"):"no vendor launch";
      const events=log.split("\n").map(s=>{try{return JSON.parse(s).type;}catch{return null;}}).filter(Boolean);
      const stage=log.startsWith("preflight")||log==="exec"||log==="no vendor launch"?log:"vendor exited";
      const sandbox=log.startsWith("sandbox preflight:")?log.replaceAll(root,"<fixture>").replaceAll(vendor,"<codex>").slice(-1200):undefined;
      diagnostic+="\n"+JSON.stringify({stage,requests,events,sandbox});
    }
    if(fixtureError)throw fixtureError;
    const rss=!measured || code!==0 ? null : win ? Number(readFileSync(join(root,"rss"),"utf8")) :
      process.platform==="darwin" ? Number(diagnostic.match(/(\d+)\s+maximum resident set size/)?.[1]) :
      Number(diagnostic.match(/native_maxrss_kib=(\d+)/)?.[1])*1024;
    if(measured && code===0)assert.ok(rss>0,"missing native peak RSS sample");
    return {code,rss,status:existsSync(statusPath)?JSON.parse(readFileSync(statusPath)):null,diagnostic};
  };
  const rootCommit=runGit("rev-parse","HEAD").toString().trim();
  const elapsed=performance.now();
  let run=await review("clean");assert.equal(run.code,0,run.diagnostic);assert.equal(run.status.status,"scoped-clean");
  assert.equal(run.status.report_produced,true);assert.ok(requests>0);
  const cleanMs=Math.round(performance.now()-elapsed), cleanRss=run.rss;
  writeFileSync(filename,source.replace(">= 100","> 100"));runGit("commit","-qam","break threshold");
  writeFileSync(filename,"dirty working copy stays out of the review\n");
  const started=performance.now();
  run=await review("findings",["--expect-findings"]);assert.equal(run.code,0,run.diagnostic);assert.equal(run.status.status,"findings");assert.ok(delivered>0);
  const findingsMs=Math.round(performance.now()-started), findingsRss=run.rss;
  const report=JSON.parse(readFileSync(jsonPath));assert.deepEqual(report.findings,[finding]);assert.ok(report.provider_report);
  run=await review("scope");assert.equal(run.code,2,run.diagnostic);assert.equal(run.status.status,"incomplete");
  run=await review("clean",["--commit",rootCommit]);assert.equal(run.code,0,run.diagnostic);
  const prior=readFileSync(jsonPath);assert.equal(JSON.parse(prior).review_status,"scoped-clean");
  run=await review("mutation");assert.equal(run.code,1,run.diagnostic);assert.equal(run.status.report_produced,false);assert.equal(run.status.reason,"source_changed");assert.deepEqual(readFileSync(jsonPath),prior);
  run=await review("timeout");assert.equal(run.code,1,run.diagnostic);assert.equal(run.status.timed_out,true);assert.ok(existsSync(ready),"timeout fixture did not start its descendant");assert.deepEqual(readFileSync(jsonPath),prior);
  run=await review("interrupt",[],true);assert.equal(run.code,130,run.diagnostic);assert.equal(run.status.status,"interrupted");assert.deepEqual(readFileSync(jsonPath),prior);
  await delay(4200);assert.ok(!existsSync(orphan),"reviewer descendant survived termination");
  runGit("restore","--worktree","discount.js");
  runGit("checkout","-q","-b","upstream",rootCommit);
  writeFileSync(join(repo,"upstream.js"),"// base branch only\n");runGit("add","upstream.js");runGit("commit","-qm","diverge base");
  runGit("checkout","-q","-b","candidate",rootCommit);
  writeFileSync(filename,source.replace(">= 100","> 100"));runGit("commit","-qam","branch regression");
  writeFileSync(filename,"dirty working copy\n");
  run=await review("branch",["--expect-findings"],false,["--mode","branch","--base","upstream"]);
  assert.equal(run.code,0,run.diagnostic);assert.equal(run.status.status,"findings");
  runGit("reset","--hard",rootCommit);
  writeFileSync(filename,source.replace(">= 100","> 100"));runGit("add","discount.js");
  writeFileSync(filename,source);
  writeFileSync(join(repo,"excluded.js"),"// ignore-membership-sentinel\n");
  writeFileSync(join(repo,"newline.js"),"// line-ending-membership-sentinel\r\n");
  const local=["--mode","local"];
  run=await review("mixed",["--expect-findings"],false,local);
  assert.equal(run.code,0,run.diagnostic);assert.equal(run.status.status,"findings");
  assert.match(run.diagnostic,/INDEX-only/);
  const indexReport=JSON.parse(readFileSync(jsonPath));
  const accepted=indexReport.findings[0];
  assert.equal(accepted.code_location.line,3);assert.equal(accepted.source_attribution.target,"index");
  assert.equal(accepted.source_attribution.source_id,"git:"+runGit("rev-parse",":discount.js").toString().trim()+":100644");
  assert.equal(accepted.source_attribution.record_id,indexReport.available_source_records[0]);
  assert.equal(indexReport.findings.length,1);assert.equal(accepted.confidence,0.6);
  assert.equal(accepted.priority,"P2");assert.equal(accepted.claim_variants[0].observations.length,2);
  assert.equal(indexReport.pass_reports[0].report.findings.length,2);
  if (oracleArg) {
    const reference=execFileSync(process.env.PYTHON || (win?"python":"python3"),
      ["-I","-B","-c","import runpy,sys; from pathlib import Path; b=runpy.run_path(sys.argv[1])['local_bundle'](Path.cwd()); assert b.paths=={'discount.js'},b.paths; print(b.mixed[0].identity)",realpathSync(oracleArg)],{cwd:repo,encoding:"utf8",env:{...process.env,HOME:home,XDG_CONFIG_HOME:join(home,".config"),GIT_CONFIG_GLOBAL:join(home,".gitconfig")}}).trim();
    assert.equal(accepted.source_attribution.record_id,reference,"native mixed record differs from the pinned Python oracle");
  }
  run=await review("mixed-wrong",[],false,local);
  assert.equal(run.code,2,run.diagnostic);assert.equal(run.status.status,"incomplete");
  const rejected=JSON.parse(readFileSync(jsonPath));assert.equal(rejected.findings.length,0);
  assert.match(rejected.attribution_rejected_findings[0].attribution_rejection_reason,/excerpt/);
  assert.equal(rejected.provider_report.findings[0].source_attribution.target,"working_tree");
  const previousLocal=readFileSync(jsonPath);
  run=await review("timeout",[],false,local);
  assert.equal(run.code,1,run.diagnostic);assert.equal(run.status.status,"reviewer_unavailable");
  assert.equal(run.status.timed_out,true);assert.equal(run.status.report_produced,false);
  assert.ok(existsSync(ready));assert.deepEqual(readFileSync(jsonPath),previousLocal);
  await delay(4200);assert.ok(!existsSync(orphan),"mixed local reviewer descendant survived timeout");
  run=await review("mutation",[],false,local);
  assert.equal(run.code,1,run.diagnostic);assert.equal(run.status.reason,"source_changed");assert.deepEqual(readFileSync(jsonPath),previousLocal);
  console.log(JSON.stringify({branch_merge_base:true,mixed_index:true,mixed_rejection:true,local_timeout:true,local_mutation:true,mixed_oracle:!!oracleArg,os:process.platform,arch:process.arch,vendor:basename(vendor),requests,clean_ms:cleanMs,findings_ms:findingsMs,clean_cli_maxrss_bytes:cleanRss,findings_cli_maxrss_bytes:findingsRss,
    clean:true,findings:"discount.js:3",scope:"incomplete",mutation:true,timeout:true,interrupt:true,python_on_path:false}));
}finally {
  if(active && active.exitCode===null){active.kill("SIGINT");await once(active,"close").catch(()=>{});}
  server.closeAllConnections();await new Promise(done=>server.close(done));rmSync(root,{recursive:true,force:true});
}
