import { referenceRelease } from "./reference-release.mjs";
// Qualify the tagged helper's decoder bridge and the native review command
// independently against each installed reviewer and its loopback provider.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { createServer as createTlsServer, request as httpsRequest } from "node:https";
import { tmpdir } from "node:os";
import { delimiter, dirname, join, resolve } from "node:path";
import { parseArgs } from "node:util";

const {positionals, values} = parseArgs({allowPositionals: true, options: {
  "fixture-provider": {type: "boolean"}, bin: {type: "string"}, model: {type: "string"},
  "large-prompt": {type: "boolean"}, "proxy-fixture": {type:"boolean"},
  "tls-fixture": {type:"boolean"}, "staged-fixture": {type:"boolean"},
  stream: {type: "boolean"}, timeout: {type: "string", default: "120"},
  "claude-tools": {type:"string"},
}});
assert.equal(positionals.length, 3, "usage: node scripts/check-engine.mjs <pinned-release-helper> <native-binary> <engine> [--bin PATH] [--fixture-provider]");
const [helper, native] = positionals.slice(0, 2).map(p => resolve(p));
const engine = positionals[2];
assert.ok(["codex","claude","pi","openclaw","amp"].includes(engine));
const fixture = values["fixture-provider"] === true;
const stagedFixture = values["staged-fixture"] === true;
assert.ok(!stagedFixture || (fixture && ["pi","claude"].includes(engine)));
const viaProxy = values["proxy-fixture"] === true;
assert.ok(!viaProxy || (fixture && ["claude","pi"].includes(engine)));
const explicitTrust = values["tls-fixture"] === true;
assert.ok(!explicitTrust || (fixture && !viaProxy && ["claude","pi","openclaw"].includes(engine)));
assert.ok(!fixture || ["codex","claude","pi","openclaw"].includes(engine));
assert.ok(!values["large-prompt"] || (fixture && engine === "pi"));
const largeInstruction = values["large-prompt"] ? "Review the threshold. ".repeat(200_000) : "";
const timeout = Number(values.timeout);
assert.ok(Number.isSafeInteger(timeout) && timeout > 0);
console.log("Engine comparison with", referenceRelease(helper));

const report = {findings: [{title: "Include the discount threshold", body: "An order of exactly 100 must qualify.",
  priority: "P2", confidence: 1, category: "regression", code_location: {file_path: "discount.js", line: 3},
  source_attribution: null}], overall_correctness: "patch is incorrect", overall_confidence: 1,
  overall_explanation: "The inclusive threshold became exclusive.", review_completion: "complete"};
const checkPiCredentials = engine === "pi" && fixture && values.stream;
if (checkPiCredentials) report.findings[0].body += " Provider values [REDACTED] and [REDACTED].";
let expectedReportText = JSON.stringify(report);
let reportText = expectedReportText;
let stagedSourceId, workingSourceId, unredactedPiBody;
const changedLine = "return total > 100;";
const workingLine = "return 100 <= total;";
const root = mkdtempSync(join(tmpdir(), "autoreview-engine-"));
const repo = join(root, "repo");
const env = fixture ? Object.fromEntries(Object.entries(process.env).filter(([k]) =>
  ["PATH","Path","SystemRoot","SYSTEMROOT","WINDIR","ComSpec","COMSPEC","PATHEXT","TMPDIR","TEMP","TMP","LANG"].includes(k))) : {...process.env};

function sendSSE(res, event, data) {
  res.write((event ? "event: " + event + "\n" : "") + "data: " + JSON.stringify(data) + "\n\n");
}

function openaiResponse(res, body) {
  const message = {role: "assistant", content: reportText};
  const base = {id: "chatcmpl-fixture", created: 1, model: body.model};
  if (!body.stream) {
    res.writeHead(200, {"Content-Type": "application/json"});
    res.end(JSON.stringify({...base, object: "chat.completion", choices: [{index: 0, message, finish_reason: "stop"}]}));
    return;
  }
  res.writeHead(200, {"Content-Type":"text/event-stream"});
  for (const [delta, finish_reason] of [[message, null], [{}, "stop"]]) {
    sendSSE(res, "", {...base, object: "chat.completion.chunk", choices: [{index: 0, delta, finish_reason}]});
  }
  res.end("data: [DONE]\n\n");
}

function anthropicResponse(res, body) {
  const schemaTool = body.tools?.find(tool => tool.name === "StructuredOutput");
  const seenResult = body.messages.some(msg => Array.isArray(msg.content) &&
    msg.content.some(block => block.type === "tool_result"));
  const tool = schemaTool && !seenResult;
  const block = tool ? {type:"tool_use", id:"toolu_fixture", name:schemaTool.name, input:report} :
    {type:"text", text:reportText};
  const stop = tool ? "tool_use" : "end_turn";
  const message = {id:"msg_fixture", type:"message", role:"assistant", model:body.model,
    content:[block], stop_reason:stop, stop_sequence:null, usage:{input_tokens:10, output_tokens:20}};
  if (!body.stream) {
    res.writeHead(200, {"Content-Type":"application/json"});
    res.end(JSON.stringify(message));
    return;
  }
  res.writeHead(200, {"Content-Type":"text/event-stream"});
  const event = (type, extra) => sendSSE(res, type, {type, ...extra});
  event("message_start", {message:{...message, content:[], stop_reason:null}});
  event("content_block_start", {index:0, content_block:tool ? {...block, input:{}} : {...block, text:""}});
  event("content_block_delta", {index:0, delta:tool ? {type:"input_json_delta", partial_json:reportText} :
    {type:"text_delta", text:reportText}});
  event("content_block_stop", {index:0});
  event("message_delta", {delta:{stop_reason:stop, stop_sequence:null}, usage:{output_tokens:20}});
  event("message_stop", {});
  res.end();
}

let server, proxy;
let requests = 0;
let tlsConnections = 0;
let delivered = false;
let fixtureError;
async function configureFixture() {
  const handle = async (req, res) => {
    try {
      const pathname = new URL(req.url, "http://localhost").pathname;
      if (req.method !== "POST" || !["/v1/chat/completions","/v1/messages","/v1/messages/count_tokens","/v1/responses"].includes(pathname)) {
        res.writeHead(404).end();
        return;
      }
      assert.ok(req.headers["x-api-key"] === "fixture" || req.headers.authorization === "Bearer fixture",
        "provider did not receive the synthetic credential");
      const chunks = [];
      let bytes = 0;
      for await (const chunk of req) {
        bytes += chunk.length;
        assert.ok(bytes <= (largeInstruction ? 6_000_000 : 4_000_000),"synthetic request exceeds fixture budget");
        chunks.push(chunk);
      }
      const body = JSON.parse(Buffer.concat(chunks));
      if (pathname.endsWith("/count_tokens")) {
        res.writeHead(200, {"Content-Type":"application/json"}).end('{"input_tokens":100}');
        return;
      }
      requests++;
      const input = JSON.stringify(body.messages ?? body.input);
      if (stagedFixture) {
        const prompt = body.messages.filter(m => m.role === "user")
          .flatMap(m => typeof m.content === "string" ? [m.content] : m.content.map(part => part.text ?? "")).join("\n");
        // The tagged and native prompts use JSON and text forms of the same frozen record.
        const recordId = prompt.match(/record_id=([a-f0-9]{64})|"record_id":\s*"([a-f0-9]{64})"/);
        assert.ok(recordId && prompt.includes(stagedSourceId), "provider lost the staged source identity");
        assert.ok(prompt.includes(workingSourceId), "provider lost the working source identity");
        assert.ok(prompt.includes(changedLine) && prompt.includes(workingLine),
          "provider must receive both the staged defect and the working-only fix");
        assert.ok(!JSON.stringify(body).includes("personal-review-guide-sentinel"));
        const attribution = {target:"index", record_id:recordId[1] ?? recordId[2], source_id:stagedSourceId,
          side:"present", column:3, excerpt:changedLine};
        if (report.findings[0].source_attribution) assert.deepEqual(report.findings[0].source_attribution, attribution);
        report.findings[0].source_attribution = attribution;
        expectedReportText = JSON.stringify(report);
        reportText = expectedReportText;
      }
      if (unredactedPiBody) reportText = expectedReportText.replace("[REDACTED] and [REDACTED]",unredactedPiBody);
      if (viaProxy) assert.ok(!input.includes("fixture-proxy-token"), "proxy credentials reached the review prompt");
      delivered ||= input.includes(changedLine);
      if (largeInstruction) assert.ok(input.includes(largeInstruction), "provider lost part of the large prompt file");
      if (pathname === "/v1/responses") {
        assert.equal(engine,"codex");
        assert.equal(body.stream,true);
        res.writeHead(200, {"Content-Type":"text/event-stream"});
        const response = {id:"resp_fixture"};
        for (const data of [
          {type:"response.created",response},
          {type:"response.output_item.done",item:{type:"message",role:"assistant",id:"msg_fixture",content:[{type:"output_text",text:reportText}]}},
          {type:"response.completed",response:{...response,usage:{input_tokens:10,output_tokens:20,total_tokens:30}}},
        ]) sendSSE(res,data.type,data);
        res.end();
        return;
      }
      const want = values["claude-tools"] === "default" ? ["WebSearch"] :
        values["claude-tools"]?.split(",").map(rule=>rule.split("(")[0]) || [];
      const toolNames = (body.tools || []).map(t => t.name === "web_search" ? "WebSearch" : t.name);
      assert.ok(toolNames.every(name => pathname === "/v1/messages" && ["StructuredOutput",...want].includes(name)),
        "unexpected reviewer tool inventory");
      for (const name of want) assert.ok(toolNames.includes(name),"missing allowed Claude tool " + name);
      if (pathname === "/v1/messages") anthropicResponse(res, body);
      else openaiResponse(res, body);
    } catch (error) {
      fixtureError = error;
      res.writeHead(400).end();
    }
  };
  if (engine === "codex" || explicitTrust) {
    // Only this fixture trusts its loopback CA. The reviewer changes cwd, so
    // it must resolve the operator's external bundle before starting the CLI.
    const ca = join(root,"ca.crt"), caKey = join(root,"ca.key");
    const cert = join(root,"loopback.crt"), key = join(root,"loopback.key"), csr = join(root,"loopback.csr");
    const config = join(root,"tls.cnf");
    writeFileSync(config,"[req]\ndistinguished_name=dn\n[dn]\n[ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign\n[server]\nsubjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n");
    const ssl = (...args) => execFileSync("openssl",args,{stdio:"pipe"});
    ssl("req","-x509","-newkey","rsa:2048","-nodes","-days","1","-subj","/CN=fixture CA","-config",config,"-extensions","ca","-out",ca,"-keyout",caKey);
    ssl("req","-new","-newkey","rsa:2048","-nodes","-subj","/CN=loopback","-config",config,"-out",csr,"-keyout",key);
    ssl("x509","-req","-in",csr,"-CA",ca,"-CAkey",caKey,"-set_serial","1","-days","1","-extfile",config,"-extensions","server","-out",cert);
    if (engine === "codex") env.CODEX_CA_CERTIFICATE = ca;
    else env.NODE_EXTRA_CA_CERTS = join("..","ca.crt");
    server = createTlsServer({key:readFileSync(key),cert:readFileSync(cert)},handle);
    server.on("connection", () => { tlsConnections++; });
  } else server = createServer(handle);
  await new Promise((yes,no) => { server.once("error",no); server.listen(0,"127.0.0.1",yes); });
  const url = (engine === "codex" || explicitTrust ? "https" : "http") + "://127.0.0.1:" + server.address().port;
  if (explicitTrust && engine === "pi") {
    const ca = readFileSync(join(root,"ca.crt"));
    writeFileSync(join(repo,"candidate-ca.pem"),ca);
    // Pi can report only a generic connection error. Independently establish
    // which trust state permits a handshake with this exact endpoint.
    const handshake = ca => new Promise((yes,no) => {
      const req = httpsRequest(url,{method:"HEAD",ca,agent:false},res => {
        res.resume();
        yes(res.statusCode);
      });
      req.once("error",no);
      req.setTimeout(4000,() => req.destroy(new Error("fixture handshake timed out")));
      req.end();
    });
    await assert.rejects(handshake([]), error => ["UNABLE_TO_VERIFY_LEAF_SIGNATURE","UNABLE_TO_GET_ISSUER_CERT_LOCALLY"].includes(error.code));
    assert.equal(await handshake(ca),404);
  }
  const home = join(root, "home");
  mkdirSync(home, {mode:0o700});
  Object.assign(env, {HOME:home, USERPROFILE:home, NO_PROXY:"127.0.0.1", no_proxy:"127.0.0.1"});
  if (viaProxy) {
    // Require an absolute-form request at the proxy for each review. A client
    // connecting directly to the loopback origin cannot pass this comparison.
    server.removeListener("request",handle);
    server.on("request",(_req,res) => res.writeHead(403).end());
    const credential = "Basic " + Buffer.from("fixture-user:fixture-proxy-token").toString("base64");
    proxy = createServer((req,res) => {
      if (!req.url.startsWith(url + "/") || req.headers["proxy-authorization"] !== credential) {
        res.writeHead(403).end();
        return;
      }
      handle(req,res);
    });
    await new Promise((yes,no) => { proxy.once("error",no); proxy.listen(0,"127.0.0.1",yes); });
    const address = "http://fixture-user:fixture-proxy-token@127.0.0.1:" + proxy.address().port;
    Object.assign(env,{HTTP_PROXY:address,HTTPS_PROXY:address,NO_PROXY:"unused.invalid",no_proxy:"unused.invalid"});
  }
  const model = {id:"reviewer", name:"Fixture reviewer", contextWindow:largeInstruction ? 2_000_000 : 64000, maxTokens:4096, input:["text"], reasoning:false};
  const provider = {baseUrl:url + "/v1", api:"openai-completions", apiKey:"fixture", models:[model]};
  if (engine === "codex") {
    const dir = join(home,"codex");
    mkdirSync(dir,{mode:0o700});
    const source = join(root,"fixture-auth.rs");
    const auth = join(root,process.platform === "win32" ? "fixture-auth.exe" : "fixture-auth");
    writeFileSync(source,'fn main() { println!("fixture"); }\n');
    execFileSync("rustc",["--crate-name","fixture_auth",source,"-o",auth],{stdio:"pipe"});
    env.CODEX_HOME = dir;
    writeFileSync(join(dir,"config.toml"),[
      'model_provider = "fixture"', '[model_providers.fixture]', 'name = "Fixture"', 'wire_api = "responses"',
      'base_url = ' + JSON.stringify(provider.baseUrl), 'supports_websockets = false',
      '[model_providers.fixture.auth]', 'command = ' + JSON.stringify(auth),
    ].join("\n") + "\n",{mode:0o600});
    return ["--codex-config","model_provider=fixture"];
  }
  if (engine === "pi") {
    const dir = join(home, "pi");
    mkdirSync(dir, {mode:0o700});
    if (stagedFixture) writeFileSync(join(dir,"AGENTS.md"),"personal-review-guide-sentinel\n");
    Object.assign(env, {PI_CODING_AGENT_DIR:dir, PI_OFFLINE:"1", PI_SKIP_VERSION_CHECK:"1",
      AUTOREVIEW_PROVIDER_ENV_ALLOW:"FIXTURE_PROVIDER_API_KEY",FIXTURE_PROVIDER_API_KEY:"fixture"});
    writeFileSync(join(dir,"models.json"), JSON.stringify({providers:{fixture:{...provider,apiKey:"FIXTURE_PROVIDER_API_KEY"}}}));
    return ["--model","fixture/reviewer"];
  }
  if (engine === "claude") {
    if (stagedFixture) writeFileSync(join(home,"CLAUDE.md"),"personal-review-guide-sentinel\n");
    Object.assign(env, {ANTHROPIC_BASE_URL:url, ANTHROPIC_API_KEY:"fixture",
      CLAUDE_CONFIG_DIR:home, CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC:"1"});
    return ["--model","claude-sonnet-4-6"];
  }
  const config = join(home, "openclaw.json");
  // This test provider has a single ephemeral loopback address and a synthetic key.
  // Scope private-network admission to that provider in the disposable config.
  writeFileSync(config, JSON.stringify({models:{providers:{fixture:{...provider,request:{allowPrivateNetwork:true}}}},
    agents:{defaults:{model:{primary:"fixture/reviewer"}}},tools:{allow:["read"],byProvider:{fixture:{allow:["read"]}}}}));
  Object.assign(env, {OPENCLAW_HOME:home, OPENCLAW_STATE_DIR:join(home,"state"), OPENCLAW_CONFIG_PATH:config});
  return ["--openclaw-config",config,"--model","fixture/reviewer"];
}

// The runtime adapter selects the authoritative payload before this hook.
// Compare each real response to the tagged parser, then let the reference
// validate the native object against the actual pass and publish the verdict.
const bridge = `
import json, pathlib, runpy, subprocess, sys
helper, binary, marker, fixture = sys.argv[1:5]
sys.argv = [helper, *sys.argv[5:]]
entry = runpy.run_path(helper)["sanitized_main"]
owner = entry.__globals__
legacy = owner["extract_json"]
if fixture == "loopback":
    def trace(fn):
        def checked(argv, *args, **kwargs):
            stage = next((key for key in ("sandbox", "exec", "config", "--version", "--help") if key in argv), "process")
            try:
                result = fn(argv, *args, **kwargs)
            except OSError as error:
                print(f"fixture-stage={stage}/os/{error.errno}", file=sys.stderr, flush=True)
                raise
            if result.returncode:
                # Record only recognized stages and fixed error classes. No
                # vendor output, command arguments or paths enter CI logs.
                output = (result.stderr or "").lower()
                reason = next((name for pattern, name in [
                    ("uid map", "uid-map"), ("make / slave", "mount-propagation"),
                    ("mount proc", "proc-mount"), ("execvp", "executable"),
                    ("namespace", "namespace"), ("permission denied", "permission"),
                    ("operation not permitted", "permission"), ("no such file", "missing-file"),
                    ("bubblewrap", "bubblewrap"), ("bwrap", "bubblewrap"),
                    ("invalid json", "invalid-json"), ("invalid config", "invalid-config"),
                    ("certificate", "tls"), ("not logged in", "authentication"),
                ] if pattern in output), "exit")
                print(f"fixture-stage={stage}/{reason}/{result.returncode}", file=sys.stderr, flush=True)
            return result
        return checked
    for name in ("run","run_with_heartbeat"):
        owner[name] = trace(owner[name])
if sys.argv[sys.argv.index("--engine")+1] == "openclaw":
    original_policy = owner["openclaw_review_overrides"]
    def policy(agents, tools):
        sections = json.dumps({"agents":agents,"tools":tools}).encode()
        result = subprocess.run([binary,"openclaw-policy"],input=sections,capture_output=True)
        if result.returncode or json.loads(result.stdout) != original_policy(agents,tools):
            raise SystemExit("native OpenClaw review policy differs from the reference")
        return json.loads(result.stdout)
    owner["openclaw_review_overrides"] = policy
    original_completion = owner["openclaw_final_output"]
    def completion(raw, selected, effective_models):
        expected = original_completion(raw, selected, effective_models)
        flags = ["--model",selected] if selected else []
        result = subprocess.run([binary,"openclaw-completion",*flags],input=raw.encode(),capture_output=True)
        if result.returncode:
            raise SystemExit("native completion refused an admitted OpenClaw response")
        actual = json.loads(result.stdout)
        if actual["final"] != expected or (actual["effective_model"] and actual["effective_model"] not in effective_models):
            raise SystemExit("native OpenClaw model or final payload mismatch")
        return actual["final"]
    owner["openclaw_final_output"] = completion
if sys.argv[sys.argv.index("--engine")+1] == "amp":
    original_attestation = owner["attest_amp_stream"]
    def attest(raw, workspace):
        expected = original_attestation(raw, workspace)
        result = subprocess.run([binary,"check-amp-stream","--workspace",str(workspace)],input=raw.encode(),capture_output=True)
        if result.returncode or json.loads(result.stdout) is not expected:
            raise SystemExit("native Amp attestation disagreed with pinned release")
        return expected
    owner["attest_amp_stream"] = attest
    original_result = owner["amp_review_result"]
    def amp_result(process, workspace, error_path, result_path):
        result = subprocess.run([binary,"amp-completion","--runtime-dir",str(workspace.parent),
                                 "--exit-code",str(process.returncode)],input=process.stdout.encode(),capture_output=True)
        try:
            expected = original_result(process,workspace,error_path,result_path)
        except SystemExit:
            if not result.returncode or result.stdout:
                raise SystemExit("native Amp completion accepted a refused process")
            raise
        if result.returncode or result.stdout.decode("utf-8") != expected:
            raise SystemExit("native Amp completion disagreed with private report selection")
        return result.stdout.decode("utf-8")
    owner["amp_review_result"] = amp_result
def decode(raw):
    result = subprocess.run([binary, "decode-result"], input=raw.encode("utf-8"), capture_output=True)
    expected = legacy(raw)
    if result.returncode or json.loads(result.stdout) != expected:
        raise SystemExit("native terminal decoder disagreed with pinned release")
    pathlib.Path(marker).touch()
    return json.loads(result.stdout)
owner["extract_json"] = decode
sys.exit(entry())
`;

async function windowsOpenClawTransport(config, prompt) {
  // v0.9.1 refuses this engine on Windows before configuration is read. This
  // transport fixture has only synthetic input and an isolated loopback key.
  const pkg = join(dirname(dirname(resolve(values.bin))),"openclaw");
  const manifest = JSON.parse(readFileSync(join(pkg,"package.json")));
  assert.equal(manifest.name,"openclaw");
  assert.equal(manifest.version,"2026.12.15");
  const {agents,tools} = JSON.parse(readFileSync(config));
  const policy = execFileSync(native,["openclaw-policy"],{input:JSON.stringify({agents,tools}),encoding:"utf8"}).trim();
  const work = join(root,"openclaw-workspace");
  mkdirSync(work);
  // npm's Windows launcher is a batch file. Execute its declared JS entry
  // with an argument vector so JSON policy reaches Node unchanged.
  const child = spawn(process.execPath,[join(pkg,manifest.bin.openclaw),"agent","exec","--message-file","-",
    "--config-override",policy,"--cwd",work,"--code-mode","direct","--json",
    "--config",config,"--model","fixture/reviewer","--timeout",String(timeout)],
    {cwd:work,env,stdio:["pipe","pipe","ignore"],timeout:(timeout+30)*1000});
  const chunks = [];
  let bytes = 0;
  child.stdout.on("data",chunk => {
    bytes += chunk.length;
    if (bytes <= 2_000_000) chunks.push(chunk);
    else child.kill();
  });
  child.stdin.on("error",() => {});
  child.stdin.end(prompt);
  const code = await new Promise((yes,no) => {child.once("error",no);child.once("close",yes);});
  if (fixtureError) throw fixtureError;
  assert.equal(code,0,"published Windows OpenClaw agent exec failed");
  assert.ok(delivered && requests > 0 && bytes <= 2_000_000);
  const envelope = JSON.parse(execFileSync(native,["openclaw-completion","--model","fixture/reviewer"],
    {input:Buffer.concat(chunks),encoding:"utf8"}));
  const decoded = JSON.parse(execFileSync(native,["decode-result"],{input:envelope.final,encoding:"utf8"}));
  assert.deepEqual(decoded,report);
  return {engine,provider:"loopback",legacy_admission:"posix-only",vendor_transport:"complete",
    native_decoded:true,fixture_requests:requests,location:"discount.js:3"};
}

try {
  mkdirSync(repo);
  const git = (...args) => execFileSync("git", ["-c","user.name=Fixture","-c","user.email=fixture@example.invalid",
    "-c","commit.gpgSign=false","-c","core.autocrlf=false", ...args], {cwd:repo, stdio:"pipe"});
  git("init","-q","--template=");
  const filename = join(repo,"discount.js");
  const source = "export function discounted(total) {\n  // Orders of exactly 100 qualify too.\n  return total >= 100;\n}\n";
  writeFileSync(filename,source);
  git("add","--","discount.js"); git("commit","-qm","inclusive discount threshold");
  writeFileSync(filename,source.replace("return total >= 100;",changedLine));
  const workingSource = source.replace("return total >= 100;",workingLine);
  let frozenIndex;
  if (stagedFixture) {
    git("add","--","discount.js");
    const [mode,oid] = git("ls-files","--stage","--","discount.js").toString().split(" ");
    stagedSourceId = `git:${oid}:${mode}`;
    workingSourceId = `sha256:${createHash("sha256").update(workingSource).digest("hex")}:${mode}`;
    frozenIndex = readFileSync(join(repo,".git","index"));
    // Keep the working fix distinct from the base line already present in the staged diff.
    writeFileSync(filename,workingSource);
    writeFileSync(join(root,"AGENTS.md"),"personal-review-guide-sentinel\n");
  } else git("commit","-qam","change discount calculation");
  const extra = fixture ? await configureFixture() : values.model ? ["--model",values.model] : [];
  const statusPath = join(root,"status.json"), reportPath = join(root,"report.json"), marker = join(root,"native-decoded");
  const humanPath=join(root,"review.txt");
  const python = process.env.PYTHON || (process.platform === "win32" ? "python" : "python3");
  const args = ["-I","-B","-c",bridge,helper,native,marker,fixture?"loopback":"configured","--mode",stagedFixture?"local":"commit","--engine",engine,
    "--max-priority","P3","--expect-findings","--engine-timeout-seconds",String(timeout),
    "--output",humanPath,"--json-output",reportPath,"--status-output",statusPath,...extra];
  if (values.bin) args.push("--" + engine + "-bin",resolve(values.bin));
  if (largeInstruction) {
    assert.ok(Buffer.byteLength(largeInstruction) > 4 * 1024 * 1024);
    writeFileSync(join(repo,"review-instructions.txt"),largeInstruction);
    args.push("--prompt-file","review-instructions.txt","--max-prompt-bytes","５_２４２_８８０","--max-review-passes","١");
  }
  if (values.stream) {
    if (engine === "pi") env.AUTOREVIEW_STREAM_ENGINE_OUTPUT = "1";
    else args.push("--stream-engine-output");
  }
  if (engine === "claude") {
    if (values["claude-tools"] === undefined) args.push("--no-tools","--no-web-search");
    else if (values["claude-tools"] !== "default") args.push("--claude-allowed-tools",values["claude-tools"]);
    if (fixture && values["claude-tools"] === "default") {
      env.AUTOREVIEW_PI_FALLBACK_MODEL = " ";
      args.push("--fallback-model", "claude=claude-fable-5");
    }
  }
  if (engine === "codex") args.push("--codex-no-fallback","--no-web-search");
  const child = spawn(python,args,{cwd:repo,env,stdio:["ignore","pipe","pipe"],timeout:(timeout*4+60)*1000});
  let diagnostic = "";
  for (const stream of [child.stdout,child.stderr]) stream.on("data",buf => {diagnostic=(diagnostic+buf).slice(-16000);});
  const code = await new Promise((yes,no) => {child.once("error",no);child.once("close",yes);});
  const status = existsSync(statusPath) ? JSON.parse(readFileSync(statusPath)) : {};
  if (fixtureError) throw fixtureError;
  if (fixture && process.platform === "win32" && engine === "openclaw") {
    assert.equal(code,2);
    assert.match(diagnostic,/requires a POSIX host with private directory permissions/);
    assert.ok(!existsSync(statusPath) && !existsSync(reportPath) && requests === 0);
    const refusal = spawnSync(native,args.slice(args.indexOf("--mode")),{cwd:repo,env,encoding:"utf8"});
    assert.equal(refusal.status,2);
    assert.match(refusal.stderr,/requires a POSIX host with private directory permissions/);
    assert.ok(!existsSync(statusPath) && !existsSync(reportPath) && requests === 0);
    const diff = git("diff","--no-ext-diff","HEAD^","HEAD","--","discount.js").toString();
    console.log(JSON.stringify(await windowsOpenClawTransport(extra[1],diff)));
  } else if (code !== 0) {
    // Keep provider output and operator configuration out of qualification logs.
    const stage = diagnostic.match(/fixture-stage=([\w/-]+)/g)?.at(-1);
    const kind = /tool sandbox preflight failed/i.test(diagnostic) ? "tool sandbox" :
      /Codex inference configuration refused/i.test(diagnostic) ? "named provider configuration" :
      /configuration could not be read/i.test(diagnostic) ? "configuration read" :
      /not logged in|invalid api key|requires AMP_API_KEY|authentication (?:failed|required)/i.test(diagnostic) ? "authentication" :
      /unsupported|requires |missing from --help|not found/i.test(diagnostic) ? "CLI capability" :
      status.reason || "review";
    throw Error(`${engine}: ${kind} failed, exit ${code}, status ${status.status ?? "unpublished"}, provider requests ${requests}${stage ? ", " + stage : ""}`);
  } else {
    assert.equal(status.status,"findings");
    assert.equal(status.report_produced,true);
    assert.ok(existsSync(marker),"native decoder did not run");
    const actual = JSON.parse(readFileSync(reportPath));
    assert.ok(actual.findings.some(f => f.code_location.file_path === "discount.js" && f.code_location.line === 3));
    if (fixture) assert.ok(delivered && requests > 0, "provider never received the committed change");
    if (largeInstruction) assert.equal(requests,1,"released helper must complete the large review in one pass");
    if (fixture && ["claude","pi","openclaw"].includes(engine)) {
      const mode = stagedFixture ? "local" : "commit";
      const base = git("rev-parse", stagedFixture ? "HEAD" : "HEAD^").toString().trim();
      const head = stagedFixture ? null : git("rev-parse", "HEAD").toString().trim();
      const nativeDigest = createHash("sha256").update(readFileSync(native)).digest("hex");
      function checkNativeStatus() {
        const { build, reviewed_scope: scope, ...incumbentStatus } = JSON.parse(readFileSync(statusPath));
        assert.equal(build.executable_sha256, nativeDigest);
        assert.equal(scope.mode, mode);
        assert.equal(scope.base, base);
        assert.equal(scope.head, head);
        assert.match(scope.source_evidence_sha256, /^[a-f0-9]{64}$/);
        assert.deepEqual(incumbentStatus, status);
      }
      const win = process.platform === "win32", gitName = win ? "git.exe" : "git";
      const execPath = execFileSync("git",["--exec-path"],{encoding:"utf8"}).trim();
      const gitBinary = [execPath,...(process.env.PATH || "").split(delimiter)].map(dir => join(dir,gitName)).find(existsSync);
      assert.ok(gitBinary, "Git is required for native review qualification");
      let path = dirname(gitBinary);
      if (!win) {
        path = join(root,"native-bin");
        mkdirSync(path);
        symlinkSync(realpathSync(gitBinary),join(path,"git"));
        if (engine === "openclaw") symlinkSync(realpathSync(process.execPath),join(path,"node"));
      }
      for (const name of ["python","python3","python.exe","python3.exe"]) {
        assert.ok(!existsSync(join(path,name)), "native operator PATH must be Python-free");
      }
      const start = requests;
      delivered = false;
      const human=readFileSync(humanPath);
      rmSync(statusPath); rmSync(reportPath); rmSync(humanPath);
      const directEnv = Object.fromEntries(Object.entries(env).filter(([k])=>k.toLowerCase() !== "path"));
      if (checkPiCredentials) {
        // The oracle supplies the expected public text. The native loopback
        // response includes both a standard and an explicitly allowed synthetic key.
        directEnv.GEMINI_API_KEY = "synthetic-stream-credential";
        directEnv.QUALIFICATION_ACCESS_TOKEN = "synthetic-stream-credential-extra";
        directEnv.AUTOREVIEW_PROVIDER_ENV_ALLOW += ",QUALIFICATION_ACCESS_TOKEN";
        unredactedPiBody = directEnv.GEMINI_API_KEY + " and " + directEnv.QUALIFICATION_ACCESS_TOKEN;
      }
      const direct = spawn(native,args.slice(args.indexOf("--mode")),
        {cwd:repo,env:{...directEnv,PATH:path},stdio:["ignore","pipe","pipe"],timeout:(timeout*4+60)*1000});
      let detail="";
      let printed = "";
      direct.stdout.on("data", bytes => { if (engine === "pi") printed = (printed + bytes).slice(-16000); });
      direct.stderr.on("data", bytes => {detail=(detail+bytes).slice(-1500);});
      const exit = await new Promise((yes,no)=>{direct.once("error",no);direct.once("close",yes);});
      if (fixtureError) throw fixtureError;
      assert.equal(exit,0,detail);
      if (engine === "pi") {
        for (const output of [diagnostic, printed]) {
          assert.equal(output.split(/\r?\n/).filter(line => line === expectedReportText).length, values.stream ? 1 : 0);
        }
      }
      if (checkPiCredentials) {
        for (const text of [printed, detail, ...[humanPath, reportPath, statusPath].map(p => readFileSync(p, "utf8"))]) {
          assert.ok(!text.includes(directEnv.GEMINI_API_KEY), "operator output included a synthetic credential");
        }
      }
      if (values.stream && engine === "claude") assert.match(detail,/claude (?:turn started|assistant message received|result received)/);
      assert.ok(requests > start && delivered, "native review failed to deliver the changed line");
      if (viaProxy) {
        for (const text of [diagnostic,detail,...[humanPath,reportPath,statusPath].map(p => readFileSync(p,"utf8"))]) {
          assert.ok(!text.includes("fixture-proxy-token"), "operator output exposed the proxy credential");
        }
      }
      if (largeInstruction) assert.equal(requests-start,1,"native helper must complete the large review in one pass");
      assert.deepEqual(readFileSync(humanPath),human,"operator report bytes must match the tagged helper");
      assert.deepEqual(JSON.parse(readFileSync(reportPath)),actual);
      checkNativeStatus();
      if (stagedFixture) {
        assert.equal(actual.findings[0].source_attribution.source_id,stagedSourceId);
        assert.equal(actual.findings[0].source_attribution.target,"index");
        assert.equal(readFileSync(filename,"utf8"),workingSource);
        assert.deepEqual(readFileSync(join(repo,".git","index")),frozenIndex);
      }
      if (explicitTrust && engine === "pi") {
        // Only the CA location changes between the positive, negative and
        // restored Pi runs. Pi itself must contact the endpoint in all three.
        const previousReport = readFileSync(reportPath), previousConnections = tlsConnections, previousRequests = requests;
        const repeatReview = ca => new Promise((yes,no) => {
          const child = spawn(native,args.slice(args.indexOf("--mode")),{cwd:repo,
            env:{...directEnv,PATH:path,NODE_EXTRA_CA_CERTS:ca},stdio:"ignore",timeout:(timeout*4+60)*1000});
          child.once("error",no);
          child.once("close",yes);
        });
        const failure = await repeatReview(join(repo,"candidate-ca.pem"));
        assert.equal(failure,1);
        const rejected = JSON.parse(readFileSync(statusPath));
        assert.equal(rejected.reason,"engine_failed");
        assert.equal(rejected.timed_out,false);
        assert.ok(tlsConnections > previousConnections && requests === previousRequests,
          `candidate CA reached ${tlsConnections-previousConnections} TLS connections and ${requests-previousRequests} HTTP requests (${rejected.reason})`);
        assert.deepEqual(readFileSync(reportPath),previousReport);
        assert.deepEqual(readFileSync(humanPath),human);
        assert.equal(rejected.report_produced,false);
        const recovery = await repeatReview(directEnv.NODE_EXTRA_CA_CERTS);
        if (fixtureError) throw fixtureError;
        assert.equal(recovery,0);
        assert.ok(requests > previousRequests, "restored external CA did not deliver another review");
        assert.deepEqual(readFileSync(reportPath),previousReport);
        checkNativeStatus();
      }
      console.log(JSON.stringify({engine,native_owner:true,provider:"loopback",python_on_path:false,
        streamed:!!values.stream,staged_source:stagedFixture,authenticated_proxy:viaProxy,external_ca:explicitTrust,
        requests:requests-start,location:"discount.js:3"}));
    }
    console.log(JSON.stringify({engine,provider:fixture?"loopback":"configured",status:status.status,exit:code,
      native_decoded:true,fixture_requests:requests,location:"discount.js:3"}));
  }
} finally {
  if (proxy) {proxy.closeAllConnections(); await new Promise(yes => proxy.close(yes));}
  if (server) {server.closeAllConnections(); await new Promise(yes => server.close(yes));}
  rmSync(root,{recursive:true,force:true});
}
