import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, readdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const report = {findings:[{title:"Restore inclusive threshold",body:"Orders at 100 qualify.",priority:"P2",confidence:1,
  category:"regression",code_location:{file_path:"discount.js",line:1},source_attribution:null}],
  overall_correctness:"patch is incorrect",overall_explanation:"The threshold became exclusive.",overall_confidence:1,review_completion:"complete"};
async function fixture(args, control) {
  if (args.includes("--help")) {
    console.log("--execute --stream-json --stream-json-input --plugin-ready-timeout --settings-file --no-ide");
    return;
  }
  if (args.includes("--version")) { console.log("amp fixture"); return; }
  const {scenario, receipt} = JSON.parse(readFileSync(control));
  const { appendFileSync } = await import("node:fs");
  const path = args[args.indexOf("--settings-file")+1], root = dirname(path);
  assert.equal(process.env.AMP_API_KEY,"fixture");
  assert.ok(process.env.HTTPS_PROXY === "http://user:fixture-proxy-token@127.0.0.1:3128");
  assert.equal(process.env.NO_PROXY,"fixture.invalid");
  assert.equal(process.env.CURL_CA_BUNDLE,join(dirname(control),"operator.pem"));
  assert.equal(process.env.SSL_CERT_DIR,undefined);
  assert.equal(process.env.REQUESTS_CA_BUNDLE,undefined);
  assert.equal(process.env.PLUGINS,"all");
  assert.equal(realpathSync(process.cwd()), realpathSync(join(root,"empty")));
  assert.deepEqual(JSON.parse(readFileSync(path))["amp.mcpPermissions"],[
    {matches:{command:"*"},action:"reject"},{matches:{url:"*"},action:"reject"}]);
  const prompt = join(root,"review-prompt.txt");
  if (args.includes("tools")) {
    assert.ok(!existsSync(prompt));
    const skills = join(process.env.HOME,".config/agents/skills");
    const [probe] = readdirSync(skills);
    assert.ok(JSON.parse(readFileSync(join(skills,probe,"mcp.json")))[probe].command);
    appendFileSync(receipt,"denial\n");
    if (scenario !== "missing-denial") console.error("error connecting to "+probe+": MCP server is not allowed by MCP permissions");
    return;
  }
  const dir = join(process.env.XDG_CONFIG_HOME,"amp/plugins");
  const [plugin] = readdirSync(dir);
  if (args.includes("plugins")) {
    assert.ok(!existsSync(prompt));
    appendFileSync(receipt,"inventory\n");
    console.log("✓ "+join(dir,plugin)+" active\ntool: autoreview_generate\nagent: autoreview-adapter\nagent mode: autoreview");
    if (scenario === "extra-plugin") console.log("extra plugin active");
    return;
  }
  const trigger = JSON.parse(readFileSync(0,"utf8"));
  assert.deepEqual(trigger.message.content,[{type:"text",text:"Run the isolated autoreview adapter."}]);
  assert.ok(!JSON.stringify(args).includes("return total > 100"));
  appendFileSync(receipt,"execute\n");
  let tool, generations = 0;
  const api = {
    registerTool(t){tool=t;},
    createAgent(definition){ assert.deepEqual(definition.tools,["autoreview_generate"]); return {definition}; },
    registerAgentMode(mode){assert.equal(mode.key,"autoreview");},
    ai:{async generate(g) {
      assert.ok(!g.prompt.includes("fixture-proxy-token"));
      assert.match(g.prompt,/return total > 100/); assert.equal(g.model,"openai/fixture"); assert.equal(g.reasoningEffort,"high");
      assert.ok(g.schema.fields.findings); assert.equal(++generations,1);
      if (scenario === "generation-error") throw new Error("fixture generation failed");
      return report;
    }},
  };
  (await import(pathToFileURL(join(dir,plugin)).href)).default(api);
  let ack, isError = false;
  try { ack = await tool.execute({}); } catch (error) { isError = true; ack = error.message; }
  assert.equal(isError, scenario === "generation-error");
  assert.equal(await tool.execute({}),"Adapter already started.");
  const msg=(role,content)=>({type:role,message:{role,content}});
  const events=[
    {type:"system",subtype:"init",cwd:process.cwd(),tools:["autoreview_generate"],mcp_servers:[]}, trigger,
    msg("assistant",[{type:"tool_use",id:"one",name:"autoreview_generate",input:{}}]),
    msg("user",[{type:"tool_result",tool_use_id:"one",is_error:isError,content:ack}]),
    msg("assistant",[{type:"text",text:"Completed."}]),{type:"result",subtype:"success",is_error:false}];
  if (scenario === "invalid-stream") events.pop();
  for (const event of events) console.log(JSON.stringify(event));
  if (scenario === "nonzero-exit") process.exitCode = 17;
  if (scenario === "vendor-124") process.exitCode = 124;
}

async function qualify(native, vendor, oracle) {
  const root = realpathSync(mkdtempSync(join(tmpdir(),"autoreview-amp-contract-")));
  try {
    const repo=join(root,"repo"), bin=join(root,"bin"), control=join(root,"control.json"), receipt=join(root,"receipt");
    mkdirSync(repo); mkdirSync(bin);
    const gitExec=execFileSync("git",["--exec-path"],{encoding:"utf8"}).trim();
    const gitBin=[gitExec,...process.env.PATH.split(delimiter)].map(d=>join(d,"git")).find(existsSync);
    symlinkSync(realpathSync(gitBin),join(bin,"git"));
    const amp=join(bin,"amp.mjs");
    writeFileSync(amp,"#!"+process.execPath+"\nprocess.argv.splice(2,0,'--fixture',"+JSON.stringify(control)+"); await import("+JSON.stringify(import.meta.url)+");\n");
    chmodSync(amp,0o755);
    const env={HOME:root,PATH:bin,TMPDIR:root,LANG:"C",AMP_API_KEY:"fixture",
      HTTPS_PROXY:"http://user:fixture-proxy-token@127.0.0.1:3128",NO_PROXY:"fixture.invalid",
      CURL_CA_BUNDLE:"../operator.pem",SSL_CERT_DIR:[root,repo].join(delimiter),REQUESTS_CA_BUNDLE:join(repo,"inside.pem")};
    const git=(...args)=>execFileSync(join(bin,"git"),["-c","user.name=Fixture","-c","user.email=fixture@example.invalid","-c","commit.gpgSign=false",...args],{cwd:repo,env});
    git("init","-q"); writeFileSync(join(repo,"discount.js"),"function discount(total) { return total > 100; }\n");
    git("add",".");git("commit","-qm","seeded threshold change");
    const head = git("rev-parse", "HEAD").toString().trim();
    const nativeDigest = createHash("sha256").update(readFileSync(native)).digest("hex");
    if (vendor) {
      const args=["--mode","commit","--engine","amp","--amp-bin",vendor,"--dry-run"];
      const selected=spawnSync(native,args,{cwd:repo,env,encoding:"utf8",timeout:20000});
      assert.equal(selected.status,0,selected.stderr);
      const missing=spawnSync(native,args,{cwd:repo,env:{...env,AMP_API_KEY:""},encoding:"utf8",timeout:20000});
      assert.notEqual(missing.status,0); assert.match(missing.stderr,/authentication/);
      console.log("installed Amp CLI passed native dry-run option checks and the explicit-key boundary");
    }
    const executed = "denial\ninventory\nexecute\n";
    for (const [scenario, stages] of [
      ["success", executed], ["missing-denial", "denial\n"], ["extra-plugin", "denial\ninventory\n"],
      ["invalid-stream", executed], ["generation-error", executed], ["nonzero-exit", executed], ["vendor-124", executed],
    ]) {
      writeFileSync(control,JSON.stringify({scenario,receipt})); writeFileSync(receipt,"");
      const json=join(root,"report.json"),status=join(root,"status.json");
      writeFileSync(json,"previous report");
      const previous = {status:"previous status"}; writeFileSync(status,JSON.stringify(previous));
      const args=["--mode","commit","--engine","amp","--amp-bin",amp,"--model","openai/fixture","--thinking","high",
        "--max-priority","P2","--json-output",json,"--status-output",status];
      const result=spawnSync(native,args,{cwd:repo,env,encoding:"utf8",timeout:20000});
      assert.equal(result.status,1,result.stderr);
      assert.equal(readFileSync(receipt,"utf8"),stages,result.stderr);
      let state = null;
      if (existsSync(status)) {
        const { build, reviewed_scope: scope, ...incumbentStatus } = JSON.parse(readFileSync(status));
        assert.equal(build.executable_sha256, nativeDigest);
        assert.equal(scope.mode, "commit");
        assert.equal(scope.head, head);
        assert.equal(scope.base, null);
        assert.match(scope.source_evidence_sha256, /^[a-f0-9]{64}$/);
        state = incumbentStatus;
      }
      if(scenario==="success") {
        assert.equal(state.status,"findings"); assert.equal(JSON.parse(readFileSync(json)).findings[0].code_location.line,1);
      } else {
        if (stages !== executed) assert.equal(state,null);
        else {
          assert.equal(state.report_produced,false);
          assert.equal(state.reason,scenario === "invalid-stream" ? "runtime_validation_failed" : "engine_failed");
          assert.equal(state.reviewer_exit_code,scenario === "nonzero-exit" ? 17 : scenario === "vendor-124" ? 124 : 0);
        }
        assert.equal(readFileSync(json,"utf8"),"previous report");
      }
      assert.ok(!readdirSync(root).some(n=>n.startsWith("autoreview-engine-")));
      if (oracle) {
        const installedPython=process.env.PATH.split(delimiter).map(d=>join(d,"python3")).find(existsSync);
        const nativeReport=readFileSync(json,"utf8");
        writeFileSync(json,"previous report"); writeFileSync(status,JSON.stringify(previous)); writeFileSync(receipt,"");
        const legacy=spawnSync(installedPython,["-I","-B",oracle,...args],{cwd:repo,env,encoding:"utf8",timeout:20000});
        assert.equal(legacy.status,result.status,legacy.stderr);
        const reference=existsSync(status) ? JSON.parse(readFileSync(status)) : null;
        assert.deepEqual(state,reference,scenario);
        if(scenario === "success") assert.deepEqual(JSON.parse(nativeReport),JSON.parse(readFileSync(json)),scenario);
        else assert.equal(nativeReport,readFileSync(json,"utf8"),scenario);
        assert.equal(readFileSync(receipt,"utf8"),stages,legacy.stderr);
      }
    }
    console.log("native Amp CLI fixture: single adapter generation, denial, inventory, result authority and cleanup passed");
  } finally { rmSync(root,{recursive:true,force:true}); }
}
if(process.argv[2]==="--fixture") await fixture(process.argv.slice(4),process.argv[3]);
else if (process.platform === "win32") {
  const result = spawnSync(resolve(process.argv[2]),["--mode","commit","--engine","amp","--dry-run"],{encoding:"utf8",timeout:10000});
  assert.equal(result.status,1,result.stderr);
  assert.match(result.stderr,/Windows via WSL/);
} else await qualify(resolve(process.argv[2]),process.argv[3],process.argv[4] && resolve(process.argv[4]));
