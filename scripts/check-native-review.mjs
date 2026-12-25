import { withHostedKeychain } from "./fixtures/macos-keychain.mjs";
import { qualifySparse } from "./fixtures/sparse-checkout.mjs";
import { qualifySplitIndex } from "./fixtures/split-index.mjs";
import { qualifyReplay, replayResponse } from "./fixtures/instruction-replay.mjs";
import { qualifyLocalFilters } from "./fixtures/local-filters.mjs";
import { inspectGitlink, qualifyGitlinks } from "./fixtures/gitlink-review.mjs";
import { inspectLocalBinary, qualifyLocalBinary } from "./fixtures/local-binary-deletion.mjs";
import { stageFixtureSymlink } from "./fixtures/tracked-symlink.mjs";
import { allocationProvider, qualifyAllocation } from "./fixtures/branch-allocation.mjs";
import { inspectBranchImages, qualifyBranchImages } from "./fixtures/branch-images.mjs";
import { inspectDeletedBinary, qualifyDeletedBinary } from "./fixtures/binary-deletion.mjs";
import { qualifyTabular, tabularReport } from "./fixtures/tabular-branch.mjs";
import { qualifyUnborn } from "./fixtures/unborn-local.mjs";
import { qualifyBranchIdentity } from "./fixtures/branch-identity.mjs";
import { inspectOmission, qualifyOmittedText } from "./fixtures/omitted-text.mjs";
import { qualifyFileLogin, loginEndpoints } from "./fixtures/codex-file-login.mjs";
import { qualifyCompressed } from "./fixtures/compressed-branch.mjs";
import { referenceRelease } from "./reference-release.mjs";
import { finishFixture, removeFixture } from "./fixtures/qualification.mjs";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { homedir, tmpdir } from "node:os";
import { basename, delimiter, join } from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";
import { performance } from "node:perf_hooks";
import { zstdDecompressSync } from "node:zlib";

const input=process.argv.slice(2);
const smoke=input[0]==="--installed-smoke";
const compressedOnly=input[0]==="--compressed-smoke";
const loginOnly=input[0]==="--login-smoke";
const keyringOnly=input[0]==="--keyring-smoke";
const replayOnly=input[0]==="--replay-smoke";
const coreOnly=input[0]==="--core-suite";
const captureOnly=input[0]==="--capture-suite";
const tabularOnly=input[0]==="--tabular-smoke";
const streamOnly=input[0]==="--stream-smoke";
const unbornOnly=input[0]==="--unborn-smoke";
const identityOnly=input[0]==="--identity-smoke";
let deletedBinaryIdentities = [];
let allocatedState;
let localBinaryState;
let gitlinkState;
const sparseOnly=input[0]==="--sparse-smoke";
const splitOnly=input[0]==="--split-smoke";
const filterOnly=input[0]==="--filter-smoke";
const gitlinkOnly=input[0]==="--gitlink-smoke";
const localBinaryOnly=input[0]==="--local-binary-smoke";
const allocationOnly=input[0]==="--allocation-smoke";
const imageOnly=input[0]==="--image-smoke";
const binaryDeletionOnly=input[0]==="--binary-deletion-smoke";
const omissionOnly=input[0]==="--omission-smoke";
if (smoke || compressedOnly || loginOnly || keyringOnly || replayOnly || coreOnly || captureOnly || tabularOnly || streamOnly || unbornOnly || identityOnly || omissionOnly || binaryDeletionOnly || imageOnly || allocationOnly || localBinaryOnly || gitlinkOnly || filterOnly || splitOnly || sparseOnly) input.shift();
const [nativeArg, vendorArg, gitArg, ...oracles] = input;
const npmLauncher=nativeArg?.endsWith(".cjs");
const releases = oracles.map(referenceRelease);
assert.ok(nativeArg && vendorArg && gitArg, "expected native, Codex and Git binary paths");
const gitPath=process.platform==="win32" && !existsSync(gitArg) ? gitArg+".exe" : gitArg;
const native = realpathSync(nativeArg), vendor = realpathSync(vendorArg), git = realpathSync(gitPath);
const root = realpathSync.native(mkdtempSync(join(realpathSync.native(tmpdir()),"autoreview-native-")));
const repo = join(root,"repo"), bin = join(root,"bin"), behavior = join(root,"behavior");
const ready = join(root,"ready"), orphan = join(root,"orphan"), filename=join(repo,"discount.js");
const jsonPath=join(root,"report.json"), statusPath=join(root,"status.json");
const win=process.platform==="win32", suffix=win?".exe":"";
let requests=0, delivered=0, fixtureError, active, primaryError, keyringReceipt;
const finding={title:"Restore the inclusive threshold",body:"An order of exactly 100 qualifies.",priority:"P2",confidence:1,
  category:"regression",code_location:{file_path:"discount.js",line:3},source_attribution:null};
const good={review_completion:"complete",findings:[],overall_correctness:"patch is correct",overall_explanation:"The selected threshold is inclusive.",overall_confidence:1};
const bad={...good,findings:[finding],overall_correctness:"patch is incorrect",overall_explanation:"The new threshold excludes an eligible order."};
const replayInstruction="--fixture=threshold\nCheck the inclusive boundary.";
let observedPasses = [], firstClaim;
const loginState={deny:false,refresh:0,policy:0,unauthenticated:0};
const attemptedModels=[];
const replayObservations=[];
let archive;
let changeUnborn;
let stageRoot, streamTurnSeen = false;
const server=createServer(async(req,res)=>{
  try {
    if (req.url==="/oauth/token" || req.url==="/backend-api/wham/config/bundle") {
      assert.equal(readFileSync(join(root,"vendor.log"),"utf8"),"exec","preflight used the saved identity");
      if(loginEndpoints(req,res,loginState)) return;
    }
    if(req.method!=="POST" || req.url!=="/v1/responses"){res.writeHead(404).end();return;}
    const loginCase=readFileSync(behavior,"utf8");
    if(loginCase==="login-namespace-ephemeral-saved") {
      assert.equal(req.headers.authorization,undefined);
      loginState.unauthenticated++;
      res.writeHead(401,{"Content-Type":"application/json"}).end(JSON.stringify({error:{message:"Authentication required",code:"invalid_api_key"}}));
      return;
    }
    const bearer=loginCase.startsWith("os-keyring-") ? "fixture-os-keyring" : loginCase==="login-file" ? "fixture-file" : loginCase==="login-subscription" ? "fixture-refreshed" : "fixture";
    assert.equal(req.headers.authorization,"Bearer "+bearer);
    if(loginCase==="login-subscription") assert.equal(req.headers["chatgpt-account-id"],"fixture-workspace");
    const chunks=[]; let received=0;
    for await(const chunk of req){received+=chunk.length;assert.ok(received<4_000_000);chunks.push(chunk);}
    const bytes=Buffer.concat(chunks);
    const request=JSON.parse(req.headers["content-encoding"]==="zstd" ? zstdDecompressSync(bytes,{maxOutputLength:4_000_000}) : bytes);
    const input=JSON.stringify(request.input);

    requests++;
    const kind=readFileSync(behavior,"utf8");
    if (kind==="stream") {
      for(let i=0; i<200 && !streamTurnSeen; i++) await delay(25);
      assert.ok(streamTurnSeen, "turn progress must reach the operator before the provider replies");
    }
    if (kind.startsWith("access-")) {
      const chosen=request.model;
      if(kind==="access-retry") {
        assert.equal(request.service_tier,"flex",chosen);
        assert.equal(existsSync(join(stageRoot,"retry","engine-stage.json")),false,"first attempt was prematurely published");
      }
      attemptedModels.push(chosen);
      if(chosen==="gpt-6.2-sol") {
        if(kind==="access-mutated") writeFileSync(filename,"changed between reviewer attempts\n");
        const message=kind==="access-credential" ? "invalid API key; do not have access to "+chosen :
          "The model "+chosen+" does not exist or you do not have access to it.";
        res.writeHead(403,{"Content-Type":"application/json"});res.end(JSON.stringify({error:{type:"invalid_request_error",code:"model_not_found",message}}));return;
      }
    }
    const multi = kind.startsWith("multi-");
    const final = multi && input.includes("final-source-sentinel");
    if (multi) observedPasses.push(final ? "other.js" : "discount.js");
    if (kind === "multi-incomplete") {
      const indexPass = observedPasses.length < 3;
      assert.equal(input.includes("# Staged Diff"), indexPass);
      assert.equal(input.includes("# Unstaged Diff"), !indexPass);
    }
    const emptyLocal=kind==="unborn-explicit-empty" || kind==="omission-only";
    const checksDiscount=kind!=="calibration-benign" && !emptyLocal && !final && !["binary-forced-commit","large-commit","compressed"].includes(kind) && !kind.startsWith("tabular") && !kind.startsWith("image-") && !kind.startsWith("allocated-") && !kind.startsWith("gitlink-");
    if (checksDiscount) assert.ok(input.includes("return total >= 100;"), "review prompt omitted committed source for "+kind);
    if (checksDiscount && kind!=="clean" && !kind.startsWith("login-")) {
      assert.ok(input.includes("return total > 100;"), "review prompt omitted new source for "+kind);
      delivered++;
    }
    if (kind==="mutation") writeFileSync(filename,"changed during review\n");
    if (kind==="findings") {
      assert.ok(request.input.some(message=>message.content?.some?.(part=>part.type==="input_text" && part.text.includes(replayInstruction))),"attached replay instruction changed");
    }
    let report=kind==="clean"?good:kind==="scope"?{...bad,findings:[{...finding,code_location:{file_path:"unchanged.js",line:1}}]}:bad;
    if (kind.startsWith("sparse-")) {
      assert.ok(!input.includes("outside-cone-test-marker"));
      report={...bad,findings:[{...finding,code_location:{file_path:"visible/discount.js",line:3}}]};
    }
    if (kind.startsWith("login-")) report=good;
    if (kind === "calibration-benign") {
      assert.ok(input.includes("safeChildPath") && input.includes("execFileAsync") && input.includes("requesterId"));
      report=good;
    }
    if (kind.startsWith("replay-")) report=replayResponse(kind,request,good,bad,replayObservations);
    if (kind.startsWith("local-binary-")) inspectLocalBinary(kind,input,localBinaryState);
    if (kind.startsWith("allocated-")) report=allocationProvider(allocatedState,kind,request,good,bad,finding);
    if (kind.startsWith("gitlink-")) report=inspectGitlink(kind,request,gitlinkState,good,bad,finding);
    if (kind.startsWith("image-")) report=inspectBranchImages(kind,request,input,bad,finding);
    if (kind==="binary-deletion" || kind==="binary-forced-commit") {
      inspectDeletedBinary(input,deletedBinaryIdentities,kind==="binary-forced-commit");
      if (kind==="binary-forced-commit") report=good;
    }
    if (kind.startsWith("omission-")) report=inspectOmission(kind,input,good,bad);
    if(kind==="unborn-explicit-empty") { assert.ok(input.includes("Zero selected changes") && input.includes("index") && input.includes("working tree")); report=good; }
    if(kind.startsWith("mixed-unborn-")) changeUnborn();
    if (kind==="stream") report={...bad,overall_explanation:"visible key-redaction-check=fixture-end"};
    if (kind.startsWith("tabular")) report=tabularReport(kind,input,good,bad,finding);
    if (kind === "compressed") {
      for (const row of archive.provenance) assert.ok(input.includes(row),row);
      assert.ok(!input.includes("working-copy-only"));
      report=input.includes("+threshold = 101") ? {...bad,findings:[{...finding,code_location:{file_path:archive.name,line:3}}]} : good;
    }
    if (kind.startsWith("evidence-")) {
      const literal = input.indexOf("literal instruction");
      assert.ok(literal >= 0 && literal < input.indexOf("# Prompt file: instructions.txt"));
      assert.ok(input.includes("file instruction") && input.includes("read-only dataset"));
      assert.equal(input.split("# Dataset: excluded.js").length, 2);
      report = {...bad, findings:[{...finding,code_location:{file_path:"excluded.js", line:1}}]};
      if (kind === "evidence-replaced") {
        const path = join(repo, "excluded.js");
        renameSync(path,join(root,"old-dataset"));
        writeFileSync(path,"read-only dataset\n");
      }
    }
    if (kind === "large-commit") {
      assert.ok(input.includes("-  return total >= 100;") && input.includes("+  return total > 100;"), "unified hunk lost the changed comparison");
      assert.ok(!input.includes("outside-hunk-sentinel"));
      report = {...bad, findings:[{...finding,code_location:{file_path:"large.js",line:253}}]};
    }
    if (kind==="filter-unused") {
      assert.ok(input.includes("@@ -3 +3 @@"), "local capture lost configured zero-context hunks");
      assert.ok(input.includes("selected-by-home-config"));
      assert.ok(!input.includes("excluded-by-home-config"));
    }
    if (kind === "configured-attributes-changed") {
      writeFileSync(join(root, "filter-project", "review-rules", "attributes"), "*.js filter=fixture=delta\n");
    }
    if (kind === "filter-attributes-changed") {
      writeFileSync(join(root, "filter-project", ".git", "info", "attributes"), "*.js filter=fixture=delta\n");
    }
    if (kind==="branch") {
      assert.ok(!input.includes("base branch only") && !input.includes("dirty working copy"),"branch prompt included changes outside its merge-base delta");
    }
    if (kind.startsWith("mixed") || (multi && !final)) {
      if (kind === "mixed") {
        assert.ok(!input.includes("policy-link") && !input.includes("unchanged-link-target"));
      }
      assert.ok(!input.includes("ignore-membership-sentinel") && !input.includes("line-ending-membership-sentinel"),"local evidence included an excluded or line-ending-only file");
      const identity=input.match(/record_id=([a-f0-9]{64})/)?.[1];
      const target=kind==="mixed-wrong" ? "working_tree" : "index";
      const sourceId=input.match(new RegExp(target+" source_id=([a-z0-9:]+)"))?.[1];
      assert.ok(identity && sourceId,"prompt omitted mixed source identities");
      const attributed={...finding,source_attribution:{record_id:identity,target,source_id:sourceId,side:"present",column:3,excerpt:"return total > 100;"}};
      if (kind === "mixed-sparse") attributed.code_location = {file_path:"visible/discount.js",line:3};
      firstClaim = attributed;
      if (kind === "multi-omit" || kind === "multi-exit") writeFileSync(behavior, kind+"-final");
      report={...bad,findings:kind==="mixed"?[attributed,{...attributed,confidence:0.6,priority:"P3"}]:[attributed]};
    }
    if (final) {
      assert.ok(!input.includes("record_id=") && !input.includes("return total > 100;"), "final prompt included a foreign mixed record");
      report = kind === "multi-cross" ? {...bad, findings:[firstClaim]} :
        kind === "multi-incomplete" ? {...good, review_completion:"incomplete"} : good;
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
      TEST_RUNTIME:join(root,"runtime"),TEST_BEHAVIOR:behavior,TEST_READY:ready,TEST_ORPHAN:orphan,TEST_DIAG:join(root,"vendor.log"),TEST_RSS:join(root,"rss")}});
  copyFileSync(shim,join(bin,"git"+suffix));
  for (const name of ["pi","claude"]) copyFileSync(shim,join(bin,name+"-probe"+suffix));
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
  Object.assign(env,{HOME:home,USERPROFILE:home,PATH:bin,CODEX_API_KEY:"fixture",ANTHROPIC_API_KEY:"fixture",AUTOREVIEW_UNRELATED_SECRET:"synthetic"});
  if (npmLauncher) {
    if (win) copyFileSync(process.execPath,join(bin,"node.exe")); else symlinkSync(realpathSync(process.execPath),join(bin,"node"));
  }
  const review=async(kind,extra=[],interrupt=false,target=["--mode","commit","--commit","HEAD"],cwd=repo,overrides={})=>{
    writeFileSync(behavior,kind);rmSync(ready,{force:true});
    const consoleInterrupt=interrupt && win;
    const measured=!smoke && ["clean","findings"].includes(kind) && (win || existsSync("/usr/bin/time"));
    const exe=npmLauncher?process.execPath:consoleInterrupt || (win && measured)?shim:measured?"/usr/bin/time":native;
    const measureArgs=win?["measure-native",native]:process.platform==="darwin"?["-l",native]:["-f","native_maxrss_kib=%M",native];
    const prefix=npmLauncher?[native]:consoleInterrupt?["interrupt-console",native]:measured?measureArgs:[];
    const child=spawn(exe,[...prefix,...target,"--engine","codex","--codex-bin",shim,...(kind.startsWith("access-") ? [] : ["--model","gpt-6.1-sol"]),
      "--max-priority","P3","--engine-timeout-seconds",kind==="timeout"?"2":"45","--json-output",jsonPath,"--status-output",statusPath,...extra],
      {cwd,env:{...env,...overrides},stdio:["ignore","pipe","pipe"]});
    active=child;
    let diagnostic="", leakedTrace=false, visibleRedaction=false;
    for(const stream of [child.stdout,child.stderr]) {
      let suffix="";
      stream.on("data",b=>{
        diagnostic=(diagnostic+b).slice(-3000);
        const text=suffix+b;
        leakedTrace ||= text.includes("unstructured-trace-canary") || text.includes("key-redaction-check=fixture-end");
        visibleRedaction ||= text.includes("key-redaction-check=[REDACTED]-end");
        suffix=text.slice(-100);
      });
    }
    if(kind==="stream-stalled") {
      child.stdout.pause();
      // Keep the OS pipe full until the native supervisor has actually exited.
      // A watchdog drains it only to terminate a failing test without leaking.
      const watchdog=setTimeout(()=>child.stdout.resume(),12_000);
      child.once("exit",()=>{ clearTimeout(watchdog); child.stdout.resume(); });
    }
    if (kind==="stream") {
      let progress="";
      child.stdout.on("data",b=>{
        progress=(progress+b).slice(-1500);
        streamTurnSeen ||= progress.includes("codex turn started");
      });
    }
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
    return {code,rss,status:existsSync(statusPath)?JSON.parse(readFileSync(statusPath)):null,diagnostic,leakedTrace,visibleRedaction};
  };
  const rootCommit=runGit("rev-parse","HEAD").toString().trim();
  const checkCompressed = () => qualifyCompressed({repo,runGit,review,jsonPath,oracles,releases,requests:()=>requests,bind:a=>{archive=a;}});
  const checkLogin = () => qualifyFileLogin({env,home,repo,review,jsonPath,state:loginState,requests:()=>requests});
  const checkTabular = () => qualifyTabular({repo,runGit,review,jsonPath,oracles,releases,requests:()=>requests});
  const checkUnborn = () => qualifyUnborn({root,home,source,runGit,review,jsonPath,oracles,requests:()=>requests,bind:fn=>{changeUnborn=fn;}});
  const checkIdentity = () => qualifyBranchIdentity({root,home,runGit,review,oracles,releases,requests:()=>requests});
  const checkSparse = () => qualifySparse({root,gitBinary:git,home,runGit,review,requests:()=>requests,jsonPath,oracles,releases});
  const checkSplit = () => qualifySplitIndex({root,home,runGit,review,requests:()=>requests,jsonPath,oracles,releases});
  const checkFilters = () => qualifyLocalFilters({root,home,runGit,review,requests:()=>requests,jsonPath,oracles,releases});
  const checkGitlinks = () => qualifyGitlinks({root,runGit,review,requests:()=>requests,jsonPath,oracles,releases,bind:s=>{gitlinkState=s;}});
  const checkLocalBinary = () => qualifyLocalBinary({root,runGit,review,requests:()=>requests,jsonPath,oracles,releases,bind:s=>{localBinaryState=s;}});
  const checkAllocation = () => qualifyAllocation({root,runGit,review,requests:()=>requests,jsonPath,oracles,releases,setState:s=>{allocatedState=s;}});
  const checkImages = () => qualifyBranchImages({root,runGit,review,requests:()=>requests,jsonPath,oracles,releases});
  const checkDeletedBinary = () => qualifyDeletedBinary({root,home,runGit,review,oracles,releases,requests:()=>requests,bind:ids=>{deletedBinaryIdentities=ids;}});
  const checkOmissions = () => qualifyOmittedText({root,home,runGit,review,oracles,releases,requests:()=>requests,jsonPath});
  const checkCapture = async () => {
    await checkCompressed();
    await checkTabular();
    await checkUnborn();
    if (releases.includes("v0.12.0")) {
      for (const check of [checkIdentity, checkOmissions, checkDeletedBinary, checkImages,
        checkAllocation, checkLocalBinary, checkGitlinks, checkFilters, checkSplit, checkSparse]) await check();
    }
  };
  const stageArgs = (name) => {
    // The released sidecar deliberately refuses a world-writable ancestor.
    stageRoot ??= realpathSync.native(mkdtempSync(join(realpathSync.native(homedir()), ".autoreview-stage-qualification-")));
    const dir=join(stageRoot,name);
    mkdirSync(dir,{mode:0o700});
    return ["--stream-engine-output","--engine-stage-dir",dir];
  };
  function checkStage(args, terminal) {
    const path=join(args[2],"engine-stage.json");
    if(win) { assert.equal(existsSync(path),false); return; }
    const raw=readFileSync(path,"utf8"), stage=JSON.parse(raw);
    assert.deepEqual([stage.terminal,stage.schema_version,stage.observation_kind,stage.spoofable,stage.provider_receipt,stage.acceptance],
      [terminal,1,"helper_local_stage",true,false,false]);
    assert.ok(stage.launch_returned);
    assert.equal(Object.keys(stage).length,15);
    assert.ok(raw.length<=4096 && raw.endsWith("\n"));
    assert.ok(!raw.includes("fixture") && !raw.includes("discount"));
    assert.ok(!existsSync(join(args[2],".engine-stage.partial")));
    return stage;
  }
  const checkStream = async () => {
    streamTurnSeen=false;
    const args=stageArgs("first-turn");
    const run=await review("stream",[...args,"--expect-findings"]);
    assert.equal(run.code,0,run.diagnostic);
    assert.equal(run.status.status,"findings");
    assert.ok(run.diagnostic.includes("codex usage: input_tokens=10"));
    assert.equal(run.leakedTrace,false);
    assert.ok(run.visibleRedaction,run.diagnostic);
    assert.ok(!readFileSync(jsonPath,"utf8").includes("key-redaction-check=fixture-end"));
    const stage=checkStage(args,"returned");
    if (stage) {
      assert.ok(stage.stdout_text_read && stage.stderr_text_read && stage.stdout_delivered_to_display &&
        stage.stderr_delivered_to_display && stage.stdout_json_object_seen && stage.stdout_stage_type_seen);
      assert.equal(stage.stage_display_generated_streams,"stdout");
      assert.equal(stage.stage_display_flushed_streams,"none");
    }
    console.log(JSON.stringify({codex_progress_before_response:true,first_stage:win?"unsupported":"returned"}));
  };
  const checkRetryStage = async () => {
    const stage=stageArgs("retry");
    attemptedModels.length=0;
    const run=await review("access-retry",[...stage,"--codex-speed","flex","--expect-findings"]);
    assert.deepEqual(attemptedModels,["gpt-6.2-sol","gpt-6.1-sol"],run.diagnostic);
    assert.equal(run.code,0,run.diagnostic);
    assert.equal(run.status.usage.attempts,2);
    assert.equal(run.status.status,"findings");
    const observed=checkStage(stage,"returned");
    if(observed) assert.ok(!observed.stdout_text_read && observed.stderr_text_read);
  };
  async function checkStalledDisplay() {
    const args=stageArgs("unread");
    // Allow the genuine capability probe to finish before the isolated
    // synthetic process fills the operator's stdout pipe.
    const started=performance.now(), run=await review("stream-stalled",[...args,"--engine-timeout-seconds","2"]);
    assert.equal(run.code,1,run.diagnostic);
    assert.ok(run.status.timed_out && existsSync(ready),run.diagnostic);
    assert.ok(performance.now()-started<11_000,"unread operator stdout blocked child cleanup");
    checkStage(args,"engine_timeout");
  }
  if (sparseOnly) { await checkSparse(); } else if (splitOnly) { await checkSplit(); } else if (filterOnly) { await checkFilters(); } else if (gitlinkOnly) { await checkGitlinks(); } else if (localBinaryOnly) { await checkLocalBinary(); } else if (allocationOnly) { await checkAllocation(); } else if (imageOnly) { await checkImages(); } else if (binaryDeletionOnly) { await checkDeletedBinary(); } else if (omissionOnly) { await checkOmissions(); } else if (identityOnly) { await checkIdentity(); } else if (unbornOnly) { await checkUnborn(); } else if (streamOnly) {
    writeFileSync(filename,source.replace(">= 100","> 100"));runGit("commit","-qam","streaming defect");
    await checkStream();
    await checkRetryStage();
    await checkStalledDisplay();
    for (const kind of ["timeout","interrupt","auth-terminal"]) {
      const args=stageArgs(kind);
      const run=await review(kind,args,kind==="interrupt");
      assert.equal(run.code,kind==="interrupt"?130:1,run.diagnostic);
      const result=checkStage(args,kind==="timeout"?"engine_timeout":kind==="interrupt"?"interrupted":"returned");
      if(result && kind==="auth-terminal") assert.ok(result.stdout_text_read && !result.stdout_delivered_to_display);
      if(result && kind==="timeout") assert.ok(result.stdout_text_read && !result.stdout_delivered_to_display);
    }
  } else if (replayOnly) {
    writeFileSync(filename,source.replace(">= 100","> 100")); runGit("commit","-qam","replay threshold");
    await qualifyReplay({root,repo,native,env,shim,behavior,commit:runGit("rev-parse","HEAD").toString().trim(),observations:replayObservations});
  } else if (captureOnly) {
    await checkCapture();
  } else if (keyringOnly) {
    const external = join(home, ".codex");
    mkdirSync(external, { mode: 0o700 });
    const config = join(external, "config.toml");
    const session = {};
    if (process.platform === "linux") {
      for (const key of ["DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR"]) {
        assert.ok(process.env[key], "the Linux fixture needs a private Secret Service session");
        session[key] = process.env[key];
      }
    }
    delete env.CODEX_API_KEY;
    const setup = { ...env, ...session, CODEX_HOME: external };
    writeFileSync(config, 'cli_auth_credentials_store="keyring"\n');
    await withHostedKeychain(home, setup, async () => {
      let loginError;
      try {
        execFileSync(vendor, ["login", "--with-api-key"], {
          cwd: home, env: setup, input: "fixture-os-keyring\n", timeout: 15000, stdio: ["pipe","pipe","pipe"],
        });
        writeFileSync(filename,source.replace(">= 100","> 100")); runGit("commit","-qam","exercise saved keyring login");
        for (const store of ["keyring","auto"]) {
          writeFileSync(config, `cli_auth_credentials_store="${store}"\n`);
          assert.ok(!existsSync(join(external, "auth.json")), "unexpected file credential");
          const before = requests;
          const result = await review("os-keyring-" + store + "-saved", ["--expect-findings"], false, undefined, repo, session);
          assert.equal(result.code, 0, result.diagnostic);
          assert.equal(result.status.status, "findings");
          assert.equal(requests, before + 1);
          assert.deepEqual(JSON.parse(readFileSync(jsonPath)).findings[0].code_location, { file_path: "discount.js", line: 3 });
        }
      } catch (error) {
        loginError=error;
        throw error;
      } finally {
        await finishFixture(loginError, [
          () => writeFileSync(config, 'cli_auth_credentials_store="keyring"\n'),
          () => execFileSync(vendor, ["logout"], { cwd: home, env: setup, timeout: 15000, stdio: "pipe" }),
        ]);
      }
    });
    keyringReceipt={ os_keyring: process.platform, stores: ["keyring","auto"], finding: "discount.js:3", logged_out: true };
  } else if (tabularOnly) { await checkTabular(); } else if (compressedOnly) { await checkCompressed(); } else if(loginOnly) { await checkLogin(); } else {
  const elapsed=performance.now();
  let run=await review("clean");assert.equal(run.code,0,run.diagnostic);assert.equal(run.status.status,"scoped-clean");
  assert.equal(run.status.report_produced,true);assert.ok(requests>0);
  const cleanMs=Math.round(performance.now()-elapsed), cleanRss=run.rss;
  if(!smoke) await checkLogin();
  writeFileSync(filename,source.replace(">= 100","> 100"));runGit("commit","-qam","break threshold");
  writeFileSync(filename,"dirty working copy stays out of the review\n");
  const started=performance.now();
  run=await review("findings",["--expect-findings","--prompt="+replayInstruction],false,["--mode=commit","--commit=HEAD"]);assert.equal(run.code,0,run.diagnostic);assert.equal(run.status.status,"findings");assert.ok(delivered>0);
  const findingsMs=Math.round(performance.now()-started), findingsRss=run.rss;
  const report=JSON.parse(readFileSync(jsonPath));assert.deepEqual(report.findings,[finding]);assert.ok(report.provider_report);
  if (smoke) {
    assert.equal(requests,2);
    console.log(JSON.stringify({installed_entry:true,provider:"loopback",reviews:requests,
      clean:true,findings:"discount.js:3",python_on_path:false}));
  } else {
  await qualifyReplay({root,repo,native,env,shim,behavior,commit:runGit("rev-parse","HEAD").toString().trim(),observations:replayObservations});
  await checkStream();
  run=await review("scope");assert.equal(run.code,2,run.diagnostic);assert.equal(run.status.status,"incomplete");
  writeFileSync(join(repo,"excluded.js"), "read-only dataset\n");
  writeFileSync(join(repo,"instructions.txt"), "file instruction\n");
  const evidence = ["--prompt","literal instruction","--prompt-file","instructions.txt","--dataset","excluded.js","--dataset","excluded.js"];
  run=await review("evidence-location",evidence);
  assert.equal(run.code,2,run.diagnostic);
  const scoped = readFileSync(jsonPath);
  assert.equal(JSON.parse(scoped).scope_rejected_findings[0].code_location.file_path,"excluded.js");
  run=await review("evidence-replaced",evidence);
  assert.equal(run.status.reason,"source_changed",run.diagnostic);
  assert.equal(run.status.report_produced,false);
  assert.deepEqual(readFileSync(jsonPath),scoped);
  rmSync(join(repo,"excluded.js"));
  rmSync(join(repo,"instructions.txt"));
  await checkRetryStage();
  for (const [kind,args,expected,status] of [
    ["access-disabled",["--codex-no-fallback"],["gpt-6.2-sol"],"reviewer_unavailable"],
    ["access-credential",[],["gpt-6.2-sol"],"reviewer_unavailable"],
    ["access-mutated",[],["gpt-6.2-sol"],"reviewer_unavailable"],
  ]) {
    attemptedModels.length=0;
    run=await review(kind,args);assert.deepEqual(attemptedModels,expected,run.diagnostic);
    assert.equal(run.status.status,status,run.diagnostic);
    if(kind==="access-mutated") assert.equal(run.status.reason,"source_changed");
    writeFileSync(filename,"dirty working copy stays out of the review\n");
  }
  run=await review("clean",["--commit",rootCommit]);assert.equal(run.code,0,run.diagnostic);
  const prior=readFileSync(jsonPath);assert.equal(JSON.parse(prior).review_status,"scoped-clean");
  run=await review("malformed-billed");
  assert.equal(run.code,1,run.diagnostic);
  assert.equal(run.status.reason,"invalid_report");
  assert.equal(run.status.usage.partial_attempts,1);
  assert.equal(run.status.usage.tokens.output_tokens,20);
  assert.deepEqual(readFileSync(jsonPath),prior);
  for (const kind of ["auth-terminal","auth-repeated"]) {
    run=await review(kind,["--engine-timeout-seconds","20"]);
    assert.equal(run.code,1,run.diagnostic);
    assert.equal(run.status.reason,"engine_failed");
    assert.equal(run.status.reviewer_exit_code,1);
    assert.equal(run.status.timed_out,false);
    assert.equal(run.status.usage.attempts,1);
    assert.deepEqual(readFileSync(jsonPath),prior);
  }
  for (const engine of ["pi","claude"]) {
    const args = ["--engine",engine,"--"+engine+"-bin",join(bin,engine+"-probe"+suffix)];
    for (const kind of ["print-old","print-exit","print-timeout"]) {
      run=await review(kind,[...args,"--engine-timeout-seconds","1"]);
      assert.equal(run.code,1,run.diagnostic);
      assert.equal(run.status.engine,engine);
      assert.equal(run.status.reason,kind === "print-old" ? "unsupported_cli" : "engine_failed");
      assert.equal(run.status.reviewer_exit_code,kind === "print-old" ? null : 124);
      assert.equal(run.status.timed_out, kind === "print-timeout");
      assert.equal(existsSync(ready),kind !== "print-old");
      assert.deepEqual(readFileSync(jsonPath),prior);
    }
  }
  run=await review("mutation");assert.equal(run.code,1,run.diagnostic);assert.equal(run.status.report_produced,false);assert.equal(run.status.reason,"source_changed");assert.deepEqual(readFileSync(jsonPath),prior);
  const timeoutStage=stageArgs("timeout"), interruptStage=stageArgs("interrupt");
  run=await review("timeout",timeoutStage);assert.equal(run.code,1,run.diagnostic);assert.equal(run.status.timed_out,true);assert.ok(existsSync(ready),"timeout fixture did not start its descendant");assert.deepEqual(readFileSync(jsonPath),prior);
  const timedStage=checkStage(timeoutStage,"engine_timeout");
  if(timedStage) assert.ok(timedStage.stdout_text_read && !timedStage.stdout_delivered_to_display);
  await checkStalledDisplay();
  run=await review("interrupt",interruptStage,true);assert.equal(run.code,130,run.diagnostic);assert.equal(run.status.status,"interrupted");assert.deepEqual(readFileSync(jsonPath),prior);
  checkStage(interruptStage,"interrupted");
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
  stageFixtureSymlink(root, repo, runGit, "policy-link", "../unchanged-link-target");
  runGit("commit", "-qm", "track policy link");
  assert.equal(runGit("status", "--porcelain", "--", "policy-link").toString(), "");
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
  for (const oracleArg of oracles) {
    const reference=execFileSync(process.env.PYTHON || (win?"python":"python3"),
      ["-I","-B","-c",`import runpy,sys
from pathlib import Path
from contextlib import nullcontext
m=runpy.run_path(sys.argv[1])
with m['capture_storage'](Path.cwd()) if 'capture_storage' in m else nullcontext():
    b=m['local_bundle'](Path.cwd())
    assert b.paths=={'discount.js'},b.paths
    print(b.mixed[0].identity)`,realpathSync(oracleArg)],{cwd:repo,encoding:"utf8",env:{...process.env,HOME:home,XDG_CONFIG_HOME:join(home,".config"),GIT_CONFIG_GLOBAL:join(home,".gitconfig")}}).trim();
    assert.equal(accepted.source_attribution.record_id,reference,"native mixed record differs from the pinned Python oracle");
  }
  run=await review("mixed-wrong",[],false,local);
  assert.equal(run.code,2,run.diagnostic);assert.equal(run.status.status,"incomplete");
  const rejected=JSON.parse(readFileSync(jsonPath));assert.equal(rejected.findings.length,0);
  assert.match(rejected.attribution_rejected_findings[0].attribution_rejection_reason,/excerpt/);
  assert.equal(rejected.provider_report.findings[0].source_attribution.target,"working_tree");
  const secondSource = join(repo,"other.js");
  writeFileSync(secondSource, "// final-source-sentinel " + "x".repeat(1800) + "\n");
  const bounded = ["--max-prompt-bytes","3200","--max-review-passes","2","--expect-findings"];
  const beforeLimit = requests;
  run = await review("multi-limit",[...bounded,"--max-review-passes","1"],false,local);
  assert.equal(run.code,1,run.diagnostic);
  assert.match(run.diagnostic,/max-review-passes/);
  assert.equal(requests,beforeLimit);
  assert.deepEqual(JSON.parse(readFileSync(jsonPath)),rejected);
  for (const kind of ["multi-success","multi-incomplete","multi-cross","multi-omit","multi-exit"]) {
    observedPasses = [];
    firstClaim = undefined;
    const previous = readFileSync(jsonPath);
    const interleaved = kind === "multi-incomplete";
    const customOrder = kind === "multi-success";
    const stagedPair = customOrder || interleaved;
    const expectedOrder = interleaved ? ["discount.js","other.js","discount.js"] :
      customOrder ? ["other.js","discount.js"] : ["discount.js","other.js"];
    if (stagedPair) {
      // The two staged files precede the working transition with default or configured Git ordering.
      runGit("add","--","other.js");
      if (customOrder) {
        mkdirSync(join(repo,".git","info"), {recursive:true});
        writeFileSync(join(repo,".git","info","exclude"), "\n/review-order\n", {flag:"a"});
        writeFileSync(join(repo,"review-order"), expectedOrder[0] + "\n");
        runGit("config","diff.orderFile","./review-order");
      }
      const currentOracle = oracles[releases.indexOf("v0.12.0")];
      if (currentOracle) {
        const script = `import json,runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
with m['capture_storage'](Path.cwd()):
    b=m['local_bundle'](Path.cwd())
    full=m['render_review_prompt']('candidate','local',None,m['mixed_bundle_chunk'](b),'',m['render_datasets']([]))
    passes=m['build_mixed_change_passes']('candidate','local',None,b,'',[],m['utf8_size'](full)-1)
    assert len(passes)>1
    text=''.join(m['materialize'](p.chunk.content) for p in passes)
    assert text==m['materialize'](b.text)
    print(json.dumps([line.split(' b/')[-1] for line in text.splitlines() if line.startswith('diff --git ')]))`;
        const paths = execFileSync(process.env.PYTHON || (win?"python":"python3"),
          ["-I","-B","-c",script,realpathSync(currentOracle)], {cwd:repo,encoding:"utf8",
            env:{...process.env,HOME:home,XDG_CONFIG_HOME:join(home,".config"),GIT_CONFIG_GLOBAL:join(home,".gitconfig")}});
        assert.deepEqual(JSON.parse(paths), [...expectedOrder.slice(0,2),"discount.js"]);
      }
    }
    run = await review(kind, interleaved ? [...bounded,"--max-review-passes","3"] : bounded, false,local);
    assert.deepEqual(observedPasses,expectedOrder,run.diagnostic);
    if (customOrder) {
      runGit("config","--unset","diff.orderFile");
      rmSync(join(repo,"review-order"));
    }
    if (stagedPair) runGit("reset","-q","HEAD","--","other.js");
    assert.ok(!existsSync(readFileSync(join(root,"runtime"),"utf8")), "review process left its private spool directory behind");
    if (kind === "multi-omit" || kind === "multi-exit") {
      assert.equal(run.code,1,run.diagnostic);
      assert.equal(run.status.reason,kind === "multi-omit" ? "invalid_report" : "engine_error");
      if (kind === "multi-exit") {
        assert.equal(run.status.reviewer_exit_code,23);
        assert.equal(run.status.usage.partial_attempts,1);
        assert.equal(run.status.usage.complete,false);
      }
      assert.equal(run.status.usage.attempts,2);
      assert.equal(run.status.report_produced,false);
      assert.deepEqual(readFileSync(jsonPath),previous);
      continue;
    }
    const aggregate = JSON.parse(readFileSync(jsonPath));
    assert.equal(run.code, kind === "multi-success" ? 0 : 2,run.diagnostic);
    assert.equal(run.status.status,kind === "multi-success" ? "findings" : "incomplete");
    assert.equal(aggregate.findings.length,1);
    assert.deepEqual(aggregate.findings[0].source_attribution,firstClaim.source_attribution);
    assert.deepEqual(aggregate.pass_reports.map(p=>p.label), expectedOrder.map((_,i)=>`chunk ${i+1}/${expectedOrder.length}`));
    assert.equal(aggregate.pass_reports[expectedOrder.indexOf("discount.js")].report.provider_report.findings.length,1);
    assert.deepEqual(aggregate.pass_reports[expectedOrder.indexOf("other.js")].report.available_source_records,[]);
    assert.equal(aggregate.usage.attempts,expectedOrder.length);
    for (const oracleArg of oracles) {
      // Run the released merge function outside the Python-free operator PATH.
      const oracleMerge = [
        "import json,runpy,sys",
        "helper=runpy.run_path(sys.argv[1])",
        "passes=json.load(sys.stdin)",
        "merged=helper['merge_chunk_reports']([(p['label'],p['report']) for p in passes])",
        "merged['review_status']=helper['review_status'](merged,complete=sys.argv[2]=='yes')",
        "print(json.dumps(merged))"
      ].join("\n");
      const expected = execFileSync(process.env.PYTHON || (win?"python":"python3"),
        ["-I","-B","-c",oracleMerge,realpathSync(oracleArg),kind === "multi-success" ? "yes" : "no"],
        {input:JSON.stringify(aggregate.pass_reports),encoding:"utf8"});
      const { usage, ...merged } = aggregate;
      assert.deepEqual(merged,JSON.parse(expected),"multi-pass aggregate differs from the pinned Python oracle");
    }
    if (kind === "multi-cross") assert.match(aggregate.attribution_rejected_findings[0].attribution_rejection_reason,/not supplied/);
  }
  rmSync(secondSource);
  const previousLocal=readFileSync(jsonPath);
  run=await review("timeout",[],false,local);
  assert.equal(run.code,1,run.diagnostic);assert.equal(run.status.status,"reviewer_unavailable");
  assert.equal(run.status.timed_out,true);assert.equal(run.status.report_produced,false);
  assert.ok(existsSync(ready));assert.deepEqual(readFileSync(jsonPath),previousLocal);
  await delay(4200);assert.ok(!existsSync(orphan),"mixed local reviewer descendant survived timeout");
  run=await review("mutation",[],false,local);
  assert.equal(run.code,1,run.diagnostic);assert.equal(run.status.reason,"source_changed");assert.deepEqual(readFileSync(jsonPath),previousLocal);
  runGit("reset","--hard",rootCommit);
  const large = "// outside-hunk-sentinel\n" + "// baseline context\n".repeat(249) + source + "// tail\n".repeat(250);
  writeFileSync(join(repo,"large.js"),large);
  runGit("add","large.js");runGit("commit","-qm","large comparison base");
  writeFileSync(join(repo,"large.js"),large.replace("return total >=", "return total >"));
  runGit("commit","-qam","large comparison regression");
  run=await review("large-commit",["--expect-findings","--max-prompt-bytes","1600","--max-review-passes","1"]);
  assert.equal(run.code,0,run.diagnostic);
  assert.equal(JSON.parse(readFileSync(jsonPath)).findings[0].code_location.line,253);
  if (!coreOnly) await checkCapture();
  console.log(JSON.stringify({large_commit_comparison:true,multi_pass_staged:true,final_pass_missing:true,foreign_record_rejected:true,branch_merge_base:true,mixed_index:true,mixed_rejection:true,local_timeout:true,local_mutation:true,oracle_releases:releases,os:process.platform,arch:process.arch,vendor:basename(vendor),requests,clean_ms:cleanMs,findings_ms:findingsMs,clean_cli_maxrss_bytes:cleanRss,findings_cli_maxrss_bytes:findingsRss,
    clean:true,findings:"discount.js:3",scope:"incomplete",mutation:true,timeout:true,interrupt:true,python_on_path:false}));
  }}
}catch(error) {
  primaryError=error;
  throw error;
}finally {
  await finishFixture(primaryError, [
    async () => {
      if(active && active.exitCode===null && active.signalCode===null) {
        const closed=once(active,"close");
        active.kill("SIGINT");
        await closed;
      }
    },
    () => server.closeAllConnections(),
    () => server.listening ? new Promise((done,reject)=>server.close(error=>error?reject(error):done())) : undefined,
    () => removeFixture(root),
    () => stageRoot ? removeFixture(stageRoot) : undefined,
  ]);
}
if(keyringReceipt) console.log(JSON.stringify(keyringReceipt));
