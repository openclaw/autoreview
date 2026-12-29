import { compareProducerHomes, withHostedKeychain } from "./fixtures/macos-keychain.mjs";
import { checkKeyringRefusal, checkSavedKeyringLogin, verifyStockKeyringVendor } from "./fixtures/stock-keyring.mjs";
import { qualifySparse } from "./fixtures/sparse-checkout.mjs";
import { qualifySplitIndex } from "./fixtures/split-index.mjs";
import { qualifyReplay, replayResponse } from "./fixtures/instruction-replay.mjs";
import { qualifyLocalFilters } from "./fixtures/local-filters.mjs";
import { qualifyGitlinkLineEndings } from "./fixtures/gitlink-line-endings.mjs";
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
import { basename, delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";
import { performance } from "node:perf_hooks";
import { zstdDecompressSync } from "node:zlib";

const input=process.argv.slice(2);
const smoke=input[0]==="--installed-smoke";
const compressedOnly=input[0]==="--compressed-smoke";
const loginOnly=input[0]==="--login-smoke";
const stockKeyring=input[0]==="--stock-keyring-smoke";
const keyringOnly=stockKeyring || input[0]==="--keyring-smoke";
const replayOnly=input[0]==="--replay-smoke";
const coreOnly=input[0]==="--core-suite";
const captureOnly=input[0]==="--capture-suite";
const localInterruptOnly=input[0]==="--local-interrupt-smoke";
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
if (smoke || compressedOnly || loginOnly || keyringOnly || replayOnly || coreOnly || captureOnly || localInterruptOnly || tabularOnly || streamOnly || unbornOnly || identityOnly || omissionOnly || binaryDeletionOnly || imageOnly || allocationOnly || localBinaryOnly || gitlinkOnly || filterOnly || splitOnly || sparseOnly) input.shift();
let npmCacheRoot;
if (smoke && input[0] === "--npm-cache") {
  input.shift();
  npmCacheRoot = resolve(input.shift());
}
const [nativeArg, vendorArg, gitArg, ...oracles] = input;
const npmLauncher=nativeArg?.endsWith(".cjs");
assert.ok(!npmCacheRoot || npmLauncher, "cached npm review needs the verified wrapper");
const releases = oracles.map(referenceRelease);
assert.ok(nativeArg && vendorArg && gitArg, "expected native, Codex and Git binary paths");
const gitPath=process.platform==="win32" && !existsSync(gitArg) ? gitArg+".exe" : gitArg;
const native = realpathSync(nativeArg), vendor = realpathSync(vendorArg), git = realpathSync(gitPath);
const root = realpathSync.native(mkdtempSync(join(realpathSync.native(tmpdir()),"autoreview-native-")));
const repo = join(root,"repo"), bin = join(root,"bin"), behavior = join(root,"behavior");
const ready = join(root,"ready"), filename=join(repo,"discount.js");
const jsonPath=join(root,"report.json"), statusPath=join(root,"status.json");
const win=process.platform==="win32", suffix=win?".exe":"";
let requests=0, delivered=0, fixtureError, active, primaryError, keyringReceipt;
let httpRequests=0;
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
let stageRoot, descendant, streamTurnSeen = false;
function sendItem(res, msg) {
  const response={id:"resp_review",status:"completed"};
  res.writeHead(200,{"Content-Type":"text/event-stream"});
  for(const event of [{type:"response.created",response},{type:"response.output_item.done",item:msg},
    {type:"response.completed",response:{...response,output:[msg],usage:{input_tokens:10,output_tokens:20,total_tokens:30}}}]){
    res.write("event: "+event.type+"\ndata: "+JSON.stringify(event)+"\n\n");
  }
  res.end();
}
const server=createServer(async(req,res)=>{
  httpRequests++;
  try {
    if (loginState.producerReply && (req.method !== "POST" || req.url !== "/v1/responses")) {
      res.writeHead(404).end(); return;
    }
    if (req.method==="GET" && req.url==="/descendant") {
      assert.equal(descendant,undefined,"unexpected second fixture descendant");
      const started=performance.now();
      descendant={response:res,lifetime:new Promise(resolve=>res.once("close",()=>resolve(performance.now()-started)))};
      res.writeHead(200,{Connection:"close"});
      res.flushHeaders();
      return;
    }
    if (req.url==="/oauth/token" || req.url==="/backend-api/wham/config/bundle") {
      assert.equal(readFileSync(join(root,"vendor.log"),"utf8"),"exec","preflight used the saved identity");
      if(await loginEndpoints(req,res,loginState)) return;
    }
    const loginCase=loginState.producerReply ? "macos-producer" : readFileSync(behavior,"utf8");
    const proxyCase = loginCase.startsWith("login-file-proxy-");
    const usesEnvProxy = proxyCase && (process.platform === "linux" || loginCase === "login-file-proxy-disabled");
    const responseTarget = usesEnvProxy ? "http://responses-proxy.invalid/v1/responses" : "/v1/responses";
    if(req.method!=="POST" || req.url!==responseTarget){res.writeHead(404).end();return;}
    if (proxyCase) {
      const features = (req.headers["x-codex-beta-features"] ?? "").split(",");
      assert.equal(features.includes("respect_system_proxy"), loginCase === "login-file-proxy-enabled");
      const proxyAuth = usesEnvProxy ? "Basic " + Buffer.from("fixture-user:fixture-proxy-token").toString("base64") : undefined;
      assert.ok(req.headers["proxy-authorization"] === proxyAuth, "unexpected fixture proxy authentication");
    }
    const chunks=[]; let received=0;
    for await(const chunk of req){received+=chunk.length;assert.ok(received<4_000_000);chunks.push(chunk);}
    const bytes=Buffer.concat(chunks);
    const request=JSON.parse(req.headers["content-encoding"]==="zstd" ? zstdDecompressSync(bytes,{maxOutputLength:4_000_000}) : bytes);
    if (loginState.producerReply) {
      const item = loginState.producerReply(req.headers.authorization, request.input);
      if (item) sendItem(res, item);
      else res.writeHead(401, {"Content-Type":"application/json"}).end(JSON.stringify({error:{message:"Authentication required",code:"invalid_api_key"}}));
      return;
    }
    const bearer=loginCase.startsWith("os-keyring-") ? "fixture-os-keyring" : loginCase.startsWith("login-file") ? "fixture-file" : loginCase==="login-subscription" ? "fixture-refreshed" : "fixture";
    const bearerMatches=req.headers.authorization==="Bearer "+bearer;
    loginState.checkInstructions?.(request,bearerMatches);
    if(loginCase==="login-namespace-ephemeral-saved") {
      assert.equal(req.headers.authorization,undefined);
      loginState.unauthenticated++;
      res.writeHead(401,{"Content-Type":"application/json"}).end(JSON.stringify({error:{message:"Authentication required",code:"invalid_api_key"}}));
      return;
    }
    assert.ok(bearerMatches,"request bearer did not match the expected fixture identity");
    if(loginCase==="login-subscription") assert.equal(req.headers["chatgpt-account-id"],"fixture-workspace");
    const input=JSON.stringify(request.input);

    requests++;
    const kind=readFileSync(behavior,"utf8");
    if (smoke && (kind === "clean" || kind === "findings")) {
      const search = request.tools.find(tool => tool.type === "web_search");
      if (kind === "clean") assert.equal(search?.external_web_access, false, "expected cached Codex search");
      else assert.equal(search, undefined, "--no-web-search still advertised search");
    }
    // A noninteractive POSIX review must be able to run an ordinary read in
    // its private shell. The tool result is the next request's evidence.
    const proxyShell = kind === "login-file-proxy-enabled";
    const shellProbe = (proxyShell || kind === "login-file" || kind === "login-namespace-ephemeral-key" || kind.startsWith("os-keyring-")) && process.platform !== "win32";
    const shellResult = shellProbe && request.input.find(item =>
      item.type === "function_call_output" && item.call_id === "private_home");
    if (shellResult) {
      assert.match(shellResult.output, /exited with code 0/i);
      const runtime = readFileSync(join(root, "runtime"), "utf8");
      assert.ok(shellResult.output.split(/\r?\n/).includes(join(runtime, "home")));
    }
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
      if(attemptedModels.length===1) {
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
    if (checksDiscount && !shellResult) assert.ok(input.includes("return total >= 100;"), "review prompt omitted committed source for "+kind);
    if (checksDiscount && !shellResult && kind!=="clean" && !kind.startsWith("login-")) {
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
      assert.ok(input.includes(".gz path:decoded line (1 for gzip-only), null source_attribution"));
      assert.ok(input.includes("Blob IDs bind bytes. Syntax/generator unverified."));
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
    if (kind.startsWith("filter-unused ")) {
      assert.ok(input.includes("0 staged, 1 unstaged, 1 untracked"));
      const [header, hunks] = JSON.parse(kind.slice("filter-unused ".length));
      const patch = request.input.flatMap(message => message.content ?? []).find(part =>
        part.type === "input_text" && part.text.includes(header));
      assert.ok(patch, "local patch header differs from the released helper");
      assert.ok(patch.text.includes(hunks), "local patch hunks differ from the released helper");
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
    const privateHomeCommand = 'printf "%s\\n" "$HOME"';
    // Managed sandboxes may supply their own transport. Check only for our
    // operator-side listener and its distinctive bypass-list entry.
    const shellCommand = proxyShell
      ? `case "$HTTP_PROXY $http_proxy $NO_PROXY $no_proxy" in *127.0.0.1:${server.address().port}*|*autoreview-proxy-control.invalid*) exit 7 ;; esac\n${privateHomeCommand}`
      : privateHomeCommand;
    const msg=shellProbe && !shellResult ? {
      type: "function_call", id: "fc_home", name: "exec_command", call_id: "private_home",
      arguments: JSON.stringify({cmd: shellCommand, login: false, yield_time_ms: 30000}),
    } : {type:"message",role:"assistant",id:"msg_review",content:[{type:"output_text",text:JSON.stringify(report)}]};
    sendItem(res,msg);
  }catch(e){fixtureError=e;if(!res.writableEnded) res.writeHead(500).end();}
});

try {
  server.listen(0,"127.0.0.1"); await once(server,"listening");
  mkdirSync(repo);mkdirSync(bin);
  const shim=join(bin,"codex-fixture"+suffix);
  execFileSync("rustc",["--crate-name","review_fixture",fileURLToPath(new URL("./fixtures/native-review-cli.rs",import.meta.url)),"-o",shim],
    {env:{...process.env,TEST_CODEX:vendor,TEST_GIT:git,TEST_URL:"http://127.0.0.1:"+server.address().port+"/v1",
      TEST_RUNTIME:join(root,"runtime"),TEST_BEHAVIOR:behavior,TEST_READY:ready,TEST_DIAG:join(root,"vendor.log"),TEST_RSS:join(root,"rss")}});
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
  const directEntry=npmLauncher ? [process.execPath,native] : [native];
  let npmEntry, cachedNpmEntry;
  if (npmLauncher) {
    if (win) {
      copyFileSync(process.execPath,join(bin,"node.exe"));
      env.ComSpec=join(env.SystemRoot ?? env.SYSTEMROOT,"System32","cmd.exe");
    } else symlinkSync(realpathSync(process.execPath),join(bin,"node"));
    const npm=win ? [process.execPath,join(dirname(process.execPath),"node_modules","npm","bin","npm-cli.js")] :
      [(process.env.PATH || "").split(delimiter).map(dir=>join(dir,"npm")).find(existsSync)];
    assert.ok(npm[0],"installed npm client required");
    // Select the installed wrapper while keeping the synthetic Git repo as npm exec's working directory.
    npmEntry=[...npm,"--prefix",resolve(dirname(native),"../../.."),"exec","--offline","--","autoreview"];
    if (npmCacheRoot) {
      const pkg=JSON.parse(readFileSync(join(dirname(native),"package.json")));
      // Pin the empty project. TMPDIR can itself live under another npm install.
      cachedNpmEntry=[...npm,"--prefix",repo,"--cache",join(npmCacheRoot,"cache"),"--userconfig",join(npmCacheRoot,"npmrc"),
        "exec","--yes","--offline","--ignore-scripts","--package="+pkg.name+"@"+pkg.version,"--","autoreview"];
    }
  }
  const review=async(kind,extra=[],interrupt=false,target=["--mode","commit","--commit","HEAD"],cwd=repo,overrides={},launcher=npmEntry ?? directEntry)=>{
    writeFileSync(behavior,kind);rmSync(ready,{force:true});
    const consoleInterrupt=interrupt && win;
    const measured=!smoke && ["clean","findings"].includes(kind) && (win || existsSync("/usr/bin/time"));
    const terminalGroup=Boolean(interrupt && !win && (launcher===npmEntry || launcher===cachedNpmEntry));
    const entry=[...launcher];
    if (consoleInterrupt) entry.unshift(shim,"interrupt-console",interrupt);
    else if (measured && win) entry.unshift(shim,"measure-native");
    else if (measured) entry.unshift("/usr/bin/time",...(process.platform==="darwin"?["-l"]:["-f","native_maxrss_kib=%M"]));
    const [exe,...prefix]=entry;
    // The pinned gpt-5.5 catalog entry uses Responses and advertises hosted
    // search. Responses Lite models omit hosted tools even with search enabled.
    const model = smoke || kind==="login-file-restricted" || kind.startsWith("login-file-proxy-") ? "gpt-5.5" : "gpt-6.1-sol";
    const child=spawn(exe,[...prefix,...target,"--engine","codex","--codex-bin",shim,...(kind.startsWith("access-") ? [] : ["--model",model]),
      "--max-priority","P3","--engine-timeout-seconds",kind==="timeout"?"2":"45","--json-output",jsonPath,"--status-output",statusPath,...extra],
      {cwd,env:{...env,...overrides},detached:terminalGroup,stdio:["ignore","pipe","pipe"]});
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
      assert.ok(existsSync(ready),diagnostic);
      if (terminalGroup) process.kill(-child.pid,interrupt);
      else child.kill(interrupt);
    }
    const [code,exitSignal]=await ended;active=null;
    let descendantMs=null;
    if (["stream","stream-stalled","interrupt","timeout"].includes(kind)) {
      assert.ok(descendant,kind+" descendant did not connect: "+diagnostic);
      // A living child holds its own socket. Kernel teardown closes it even
      // when the reviewer leader has already exited or the operator pipe stalls.
      try {
        if (!descendant.response.closed) await once(descendant.response,"close",{signal:AbortSignal.timeout(2000)});
        descendantMs=Math.round(await descendant.lifetime);
      } catch (cause) {
        throw new Error(kind+" reviewer descendant survived termination",{cause});
      } finally {
        descendant.response.destroy();
        descendant=undefined;
      }
    }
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
    return {code,exitSignal,rss,descendantMs,status:existsSync(statusPath)?JSON.parse(readFileSync(statusPath)):null,diagnostic,leakedTrace,visibleRedaction};
  };
  const rootCommit=runGit("rev-parse","HEAD").toString().trim();
  const checkCompressed = () => qualifyCompressed({repo,runGit,review,jsonPath,oracles,releases,requests:()=>requests,bind:a=>{archive=a;}});
  const checkLogin = () => qualifyFileLogin({env,home,repo,review,jsonPath,state:loginState,vendor,requests:()=>requests,shim,
    proxyUrl:"http://fixture-user:fixture-proxy-token@127.0.0.1:"+server.address().port});
  const checkTabular = () => qualifyTabular({repo,runGit,review,jsonPath,oracles,releases,requests:()=>requests});
  const checkUnborn = () => qualifyUnborn({root,home,source,runGit,review,jsonPath,oracles,requests:()=>requests,bind:fn=>{changeUnborn=fn;}});
  const checkIdentity = () => qualifyBranchIdentity({root,home,runGit,review,oracles,releases,requests:()=>requests});
  const checkSparse = () => qualifySparse({root,gitBinary:git,home,runGit,review,requests:()=>requests,jsonPath,oracles,releases});
  const checkSplit = () => qualifySplitIndex({root,home,runGit,review,requests:()=>requests,jsonPath,oracles,releases});
  const checkFilters = () => qualifyLocalFilters({root,home,gitExecutable:git,runGit,review,requests:()=>requests,jsonPath,oracles,releases});
  const checkGitlinks = async () => {
    qualifyGitlinkLineEndings({root, git, native, vendor, env, tagged: realpathSync(oracles[releases.indexOf("v0.12.0")])});
    await qualifyGitlinks({root,runGit,review,requests:()=>requests,jsonPath,oracles,releases,bind:s=>{gitlinkState=s;}});
  };
  const checkLocalBinary = () => qualifyLocalBinary({root,runGit,review,requests:()=>requests,jsonPath,oracles,releases,bind:s=>{localBinaryState=s;}});
  const checkAllocation = () => qualifyAllocation({root,runGit,review,requests:()=>requests,jsonPath,oracles,releases,setState:s=>{allocatedState=s;}});
  const checkImages = () => qualifyBranchImages({root,runGit,review,requests:()=>requests,jsonPath,oracles,releases});
  const checkDeletedBinary = () => qualifyDeletedBinary({root,home,runGit,review,oracles,releases,requests:()=>requests,bind:ids=>{deletedBinaryIdentities=ids;}});
  const checkOmissions = () => qualifyOmittedText({root,home,runGit,review,oracles,releases,requests:()=>requests,jsonPath});
  const checkLocalInterrupt = async () => {
    const fixture = join(root, "paused-local-diff");
    mkdirSync(fixture);
    const git = (...args) => runGit("-C", fixture, ...args);
    git("init", "--template=", "-b", "main");
    for (const file of ["staged.txt", "working.txt"]) writeFileSync(join(fixture, file), "base\n");
    git("add", "."); git("commit", "-qm", "base");
    const source = "ordinary changed line\n".repeat(12_000);
    for (const file of ["staged.txt", "working.txt"]) writeFileSync(join(fixture, file), source);
    git("add", "staged.txt");
    const indexPath = join(fixture, ".git", "index");
    const index = readFileSync(indexPath);
    const human = join(root, "previous-local-report.txt");
    const prior = existsSync(jsonPath) ? readFileSync(jsonPath) : Buffer.from("{}\n");
    writeFileSync(jsonPath, prior);
    writeFileSync(human, "prior report\n");
    for (const layer of ["staged", "working"]) {
      const before = requests;
      const run = await review("local-" + layer + "-interrupt", ["--output", human],
        win ? "SIGBREAK" : "SIGINT", ["--mode", "local"], fixture);
      assert.equal(run.code, 130, run.diagnostic);
      assert.equal(run.status.reason, "interrupted");
      assert.equal(run.status.report_produced, false);
      assert.equal(requests, before);
      assert.equal(readFileSync(human, "utf8"), "prior report\n");
      assert.deepEqual(readFileSync(jsonPath), prior);
      assert.deepEqual(readFileSync(indexPath), index);
      for (const file of ["staged.txt", "working.txt"]) assert.equal(readFileSync(join(fixture, file), "utf8"), source);
      const marker = readFileSync(ready, "utf8");
      assert.match(marker, /^\d+ \d+$/, "paused diff producer resumed before cancellation");
      const [wrapper, producer] = marker.split(" ").map(Number);
      const exited = (pid, allowZombie) => {
        try {
          process.kill(pid, 0);
          if (allowZombie && process.platform === "linux") {
            // The wrapper and Git die together. Linux init may not yet have
            // collected the orphan's exit record; only accept a terminal state.
            const stat = readFileSync("/proc/" + pid + "/stat", "utf8");
            return /^[ZX] /.test(stat.slice(stat.lastIndexOf(")") + 2));
          }
          return false;
        } catch (e) {
          if (e.code === "ESRCH" || (allowZombie && process.platform === "linux" && e.code === "ENOENT")) return true;
          throw e;
        }
      };
      for (let i = 0; i < 40 && !(exited(wrapper, false) && exited(producer, true)); i++) await delay(25);
      assert.ok(exited(wrapper, false) && exited(producer, true), "an owned Git producer survived cancellation");
    }
    console.log(JSON.stringify({local_diff_interrupt:["staged","working"], bytes_before_pause:102400,
      wrapper_reaped:true, git_producer_stopped:true, prior_outputs_preserved:true}));
  };
  const checkCapture = async () => {
    await checkLocalInterrupt();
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
    const run=await review("stream",["--engine-stage-dir",args[2],"--expect-findings"],false,undefined,repo,{AUTOREVIEW_STREAM_ENGINE_OUTPUT:"1"});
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
  const checkModelRetries = async () => {
    const stage=stageArgs("retry");
    attemptedModels.length=0;
    const run=await review("access-retry",[...stage,"--codex-speed","flex","--no-web-search","--expect-findings"]);
    assert.deepEqual(attemptedModels,["gpt-6.2-sol","gpt-6.1-sol"],run.diagnostic);
    assert.equal(run.code,0,run.diagnostic);
    assert.equal(run.status.usage.attempts,2);
    assert.equal(run.status.status,"findings");
    const observed=checkStage(stage,"returned");
    if(observed) assert.ok(!observed.stdout_text_read && observed.stderr_text_read);

    const launchers = [directEntry];
    const released = releases.indexOf("v0.12.0");
    if (released >= 0) {
      // Invoke the tagged helper by absolute path without changing the
      // operator PATH used by the native comparison.
      const python = execFileSync(process.env.PYTHON || (win ? "python" : "python3"),
        ["-I", "-c", "import sys; sys.stdout.buffer.write(sys.executable.encode('utf-8'))"],
        {encoding: "utf8"});
      launchers.unshift([python, "-I", "-B", resolve(oracles[released])]);
    }
    for (const launcher of launchers) {
      for (const [primary, fallback] of [
        ["gpt-6.1-sol", "gpt-6-sol"],
        ["gpt-6-sol", "gpt-6-luna"],
        ["gpt-5.6-sol", "gpt-5.6-terra"],
        ["gpt-6.1-sol", null],
      ]) {
        attemptedModels.length = 0;
        const args = ["--model", primary, "--no-web-search", "--expect-findings"];
        if (!fallback) args.push("--codex-no-fallback");
        // A successful fallback must publish new bytes. The disabled case
        // starts with that genuine previous finding and must leave it intact.
        const prior = fallback ? undefined : readFileSync(jsonPath);
        if (fallback) rmSync(jsonPath, {force: true});
        const kind = launcher === directEntry ? "access-explicit" : "access-explicit-reference";
        rmSync(statusPath, {force: true});
        const result = await review(kind, args, false, undefined, repo, {}, launcher);
        assert.deepEqual(attemptedModels, fallback ? [primary, fallback] : [primary], result.diagnostic);
        assert.equal(result.status?.status, fallback ? "findings" : "reviewer_unavailable", result.diagnostic);
        assert.equal(result.status.report_produced, Boolean(fallback), result.diagnostic);
        assert.equal(result.code, fallback ? 0 : 1, result.diagnostic);
        if (fallback) {
          assert.deepEqual(JSON.parse(readFileSync(jsonPath)).findings[0].code_location,
            {file_path: "discount.js", line: 3});
        } else {
          assert.deepEqual(readFileSync(jsonPath), prior);
        }
      }
      console.log(JSON.stringify({
        codex_model_selection: launcher === directEntry ? "native" : "v0.12.0",
        explicit_fallback_pairs: 3,
        disabled_fallback_requests: 1,
        previous_report_preserved: true,
      }));
    }
  };
  async function checkStalledDisplay() {
    const args=stageArgs("unread");
    // Allow the genuine capability probe to finish before the isolated
    // synthetic process fills the operator's stdout pipe.
    const started=performance.now(), run=await review("stream-stalled",[...args,"--engine-timeout-seconds","2"]);
    assert.equal(run.code,1,run.diagnostic);
    assert.ok(run.status.timed_out && existsSync(ready),run.diagnostic);
    assert.ok(run.descendantMs<4000,"two-second reviewer deadline left the child running for "+run.descendantMs+" ms");
    assert.ok(performance.now()-started<11_000,"unread operator stdout blocked child cleanup");
    const stage=checkStage(args,"engine_timeout");
    if (stage) assert.ok(stage.stdout_delivered_to_display,"stalled row did not reach the display");
    console.log(JSON.stringify({stalled_output_descendant_ms:run.descendantMs}));
  }
  if (localInterruptOnly) { await checkLocalInterrupt(); } else if (sparseOnly) { await checkSparse(); } else if (splitOnly) { await checkSplit(); } else if (filterOnly) { await checkFilters(); } else if (gitlinkOnly) { await checkGitlinks(); } else if (localBinaryOnly) { await checkLocalBinary(); } else if (allocationOnly) { await checkAllocation(); } else if (imageOnly) { await checkImages(); } else if (binaryDeletionOnly) { await checkDeletedBinary(); } else if (omissionOnly) { await checkOmissions(); } else if (identityOnly) { await checkIdentity(); } else if (unbornOnly) { await checkUnborn(); } else if (streamOnly) {
    writeFileSync(filename,source.replace(">= 100","> 100"));runGit("commit","-qam","streaming defect");
    await checkStream();
    await checkModelRetries();
    await checkStalledDisplay();
    for (const kind of ["timeout","interrupt","auth-terminal"]) {
      const args=stageArgs(kind);
      const signal=kind==="interrupt" && (win?"SIGBREAK":"SIGINT");
      const run=await review(kind,args,signal);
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
    const stockVersion = stockKeyring ? verifyStockKeyringVendor(vendor, home, env) : undefined;
    const setup = { ...env, ...session, CODEX_HOME: external };
    writeFileSync(config, 'cli_auth_credentials_store="keyring"\n');
    await withHostedKeychain(home, setup, async inspectHomes => {
      let loginError, producerError;
      try {
        execFileSync(vendor, ["login", "--with-api-key"], {
          cwd: home, env: setup, input: "fixture-os-keyring\n", timeout: 15000, stdio: ["pipe","pipe","pipe"],
        });
        if (inspectHomes) {
          const reviewerHome = join(root, "keyring-producer-home");
          mkdirSync(reviewerHome, { mode: 0o700 });
          await compareProducerHomes({
            env: setup, reviewerHome, origin: "http://127.0.0.1:" + server.address().port,
            run: async (args, env, reply) => {
              assert.ok(!existsSync(join(external, "auth.json")), "producer control needs an OS-stored identity");
              loginState.producerReply = reply;
              try {
                const child = spawn(vendor, args, { cwd: repo, env, stdio: "ignore", timeout: 30000, killSignal: "SIGKILL" });
                const [code] = await once(child, "close").catch(() => [null]);
                assert.ok(!existsSync(join(external, "auth.json")), "producer wrote a file credential");
                return code;
              } finally {
                delete loginState.producerReply;
              }
            },
            publish: receipt => console.log(JSON.stringify({macos_keyring_producer: receipt})),
          }).catch(error => { producerError = error; });
        }
        writeFileSync(filename,source.replace(">= 100","> 100")); runGit("commit","-qam","exercise saved keyring login");
        const marker = "saved-login-qualification-guide";
        writeFileSync(join(repo, "AGENTS.md"), marker + "-checkout", { flag: "wx" });
        writeFileSync(join(external, "AGENTS.md"), marker + "-profile", { flag: "wx" });
        const override = join(external, "AGENTS.override.md");
        const includedGuides = new Set();
        for (const store of ["keyring","auto"]) {
          writeFileSync(config, `cli_auth_credentials_store="${store}"\n`);
          assert.ok(!existsSync(join(external, "auth.json")), "unexpected file credential");
          if (stockKeyring) {
            checkSavedKeyringLogin(vendor, home, setup);
            const prior = Buffer.from('{"previous":"saved review"}\n');
            writeFileSync(jsonPath, prior);
            rmSync(statusPath, { force: true });
            const before = httpRequests;
            const result = await review("os-keyring-stock-" + store + "-saved", ["--expect-findings"], false, undefined, repo, session);
            checkKeyringRefusal(result);
            assert.equal(httpRequests, before, "refused review contacted the loopback service");
            assert.equal(readFileSync(ready, "utf8"), "keyring exec help", "expected only a successful Codex help probe");
            assert.deepEqual(readFileSync(jsonPath), prior);
            assert.ok(!existsSync(join(external, "auth.json")), "refused review wrote a file credential");
            checkSavedKeyringLogin(vendor, home, setup);
            continue;
          }
          const before = requests;
          let observed = 0;
          let homeStatus;
          loginState.checkInstructions = (request, bearerMatches) => {
            const text = JSON.stringify(request);
            for (const guide of ["checkout", "profile", "refresh"]) {
              if (text.includes(marker + "-" + guide)) includedGuides.add(store + "/" + guide);
            }
            if (++observed === 1) writeFileSync(override, marker + "-refresh", { flag: "wx" });
            // The request captures the cold lookup before either status probe can warm it.
            if (inspectHomes) {
              const runtime = readFileSync(join(root,"runtime"),"utf8");
              homeStatus ??= inspectHomes(vendor, store, join(runtime,"home"));
              console.log(JSON.stringify({ macos_keyring: {
                store, request: observed, ...homeStatus, bearer_matches: bearerMatches,
              } }));
            }
          };
          // POSIX refreshes within the same review after the private shell read.
          // Windows reopens the profile on a second launch with the saved login.
          for (let attempt = 0; attempt < (win ? 2 : 1); attempt++) {
            const result = await review("os-keyring-" + store + "-saved", ["--expect-findings"], false, undefined, repo, session);
            assert.equal(result.code, 0, result.diagnostic);
            assert.equal(result.status.status, "findings");
            assert.deepEqual(JSON.parse(readFileSync(jsonPath)).findings[0].code_location, { file_path: "discount.js", line: 3 });
          }
          assert.equal(requests, before + 2);
          assert.equal(observed, 2);
          assert.ok(!existsSync(join(external, "auth.json")), "review created a file credential");
          delete loginState.checkInstructions;
          rmSync(override);
        }
        assert.deepEqual([...includedGuides], [], "saved login included personal instructions");
        if (producerError) throw producerError;
      } catch (error) {
        loginError = producerError && error !== producerError
          ? new AggregateError([error, producerError], "integrated review and producer controls failed", { cause: error })
          : error;
        throw loginError;
      } finally {
        await finishFixture(loginError, [
          () => writeFileSync(config, 'cli_auth_credentials_store="keyring"\n'),
          () => execFileSync(vendor, ["logout"], { cwd: home, env: setup, timeout: 15000, stdio: "pipe" }),
        ]);
      }
    });
    keyringReceipt={ os_keyring: process.platform, stores: ["keyring","auto"], logged_out: true,
      ...(stockKeyring ? { vendor: stockVersion, status: "reviewer_unavailable",
        reason: "codex_home_instructions_unsupported", review_requests: 0, previous_report_preserved: true }
        : { status: "findings", finding: "discount.js:3", isolated_requests: 4 }) };
  } else if (tabularOnly) { await checkTabular(); } else if (compressedOnly) { await checkCompressed(); } else if(loginOnly) { await checkLogin(); } else {
  const elapsed=performance.now();
  // Exercise argument overrides through a completed review with the installed Codex CLI.
  let run = await review("clean", ["--max-review-passes", "1"], false, undefined, repo, {
    AUTOREVIEW_ENGINE_TIMEOUT_SECONDS: "0",
    AUTOREVIEW_MAX_REVIEW_PASSES: "0",
  });
  assert.equal(run.code, 0, run.diagnostic);
  assert.equal(run.status.status, "scoped-clean");
  assert.equal(run.status.report_produced,true);assert.ok(requests>0);
  const cleanMs=Math.round(performance.now()-elapsed), cleanRss=run.rss;
  if(!smoke) await checkLogin();
  writeFileSync(filename,source.replace(">= 100","> 100"));runGit("commit","-qam","break threshold");
  writeFileSync(filename,"dirty working copy stays out of the review\n");
  const started=performance.now();
  let promptArg="--prompt="+replayInstruction;
  if (win && npmEntry) {
    // npm exec invokes cmd.exe on Windows. Carry multiline text across the batch shim in a file.
    const promptFile="review instructions.txt";
    writeFileSync(join(repo,promptFile),replayInstruction);
    promptArg="--prompt-file="+promptFile;
  }
  const findingArgs=["--expect-findings","--no-web-search",promptArg];
  run=await review("findings",findingArgs,false,["--mode=commit","--commit=HEAD"]);assert.equal(run.code,0,run.diagnostic);assert.equal(run.status.status,"findings");assert.ok(delivered>0);
  const findingsMs=Math.round(performance.now()-started), findingsRss=run.rss;
  const report=JSON.parse(readFileSync(jsonPath));assert.deepEqual(report.findings,[finding]);assert.ok(report.provider_report);
  if (smoke) {
    assert.equal(requests,2);
    const receipt={installed_entry:true,provider:"loopback",reviews:requests,
      clean:true,findings:"discount.js:3",web_search:{default:"cached",opt_out:"disabled"},python_on_path:false};
    if (npmEntry) {
      const launchers={launcher:directEntry,npm_exec:npmEntry};
      if (cachedNpmEntry) {
        rmSync(jsonPath);
        rmSync(statusPath);
        const cached=await review("findings",findingArgs,false,undefined,repo,{},cachedNpmEntry);
        assert.equal(cached.code,0,cached.diagnostic);
        assert.equal(cached.status.status,"findings");
        assert.equal(cached.status.report_produced,true);
        assert.deepEqual(JSON.parse(readFileSync(jsonPath)).findings,[finding]);
        assert.equal(requests,3,"the cached wrapper must complete its own review");
        receipt.reviews=requests;
        receipt.npm_cached_finding="discount.js:3";
        launchers.npm_cache=cachedNpmEntry;
      }
      const prior=readFileSync(jsonPath);
      const signals=win ? ["SIGINT","SIGBREAK"] : ["SIGINT","SIGTERM"];
      receipt.interrupts={};
      for (const [name,launcher] of Object.entries(launchers)) {
        const exits={};
        for (const signal of signals) {
          rmSync(statusPath,{force:true});
          const interrupted=await review("interrupt",[],signal,undefined,repo,{},launcher);
          const nativeExit=signal==="SIGTERM" ? 143 : 130;
          assert.equal(interrupted.status?.status,"interrupted",name+" "+signal);
          assert.equal(interrupted.status.reason,"interrupted");
          assert.equal(interrupted.status.exit_code,nativeExit);
          assert.equal(interrupted.status.signal_number,nativeExit-128);
          assert.equal(interrupted.status.report_produced,false);
          assert.deepEqual(readFileSync(jsonPath),prior);
          if (launcher!==directEntry && !win && interrupted.code===null) {
            assert.equal(interrupted.exitSignal,signal,interrupted.diagnostic);
          } else if (launcher!==directEntry && win && interrupted.code!==nativeExit) {
            // npm kills its cmd.exe child on Ctrl+C. Ctrl+Break can terminate npm itself.
            // Require the native interruption above even when npm returns its own exit status.
            assert.equal(interrupted.code,signal==="SIGINT" ? 1 : 0xC000013A,interrupted.diagnostic);
          } else {
            assert.equal(interrupted.code,nativeExit,interrupted.diagnostic);
          }
          exits[signal]=interrupted.code ?? interrupted.exitSignal;
        }
        receipt.interrupts[name]=exits;
      }
    }
    console.log(JSON.stringify(receipt));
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
  await checkModelRetries();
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
    const cleanup = /(?:^|\n)reviewer process cleanup: [^\r\n]+ \(os error ([1-9][0-9]{0,9})\)(?=\r?\n|$)/
      .exec(run.diagnostic);
    const errno = Number(cleanup?.[1]);
    const context = errno <= 0x7fffffff ? kind + " (cleanup errno " + errno + ")" : kind;
    assert.equal(run.code,1,context);
    assert.equal(run.status.reason,"engine_failed",context);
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
  run=await review("interrupt",interruptStage,win?"SIGBREAK":"SIGINT");assert.equal(run.code,130,run.diagnostic);assert.equal(run.status.status,"interrupted");assert.deepEqual(readFileSync(jsonPath),prior);
  checkStage(interruptStage,"interrupted");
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
