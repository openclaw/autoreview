import { referenceRelease } from "./reference-release.mjs";
// Exercise both producers and submitters. Each producer owns its frozen
// prompts; both submitters must preserve its exact public outcome.
import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const [helper, binary] = process.argv.slice(2,4).map((p) => resolve(p));
const allocationOnly = process.argv[4] === "--allocation-smoke";
const python = process.env.PYTHON || "python3";
const oracle = [python, "-I", "-B", helper];
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const nativeDigest = digest(readFileSync(binary));
console.log("Guest exchange comparison with", referenceRelease(helper));
const root = mkdtempSync(join(tmpdir(), "autoreview-handoff-"));
const repo = join(root, "repo");
const env = Object.fromEntries(Object.entries(process.env).filter(([k]) =>
  ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "SYSTEMROOT"].includes(k)));
env.HTTPS_PROXY = "http://fixture:synthetic-pass@proxy.invalid";
const clean = { findings: [], overall_correctness: "patch is correct",
  overall_explanation: "The supplied change was reviewed.", overall_confidence: 1, review_completion: "complete" };
const finding = { title: "Include the threshold itself", body: "A total of 100 should qualify.",
  priority: "P2", confidence: 1, category: "regression", code_location: { file_path: "shipping.js", line: 1 },
  source_attribution: null };
const incorrect = { ...clean, findings: [finding], overall_correctness: "patch is incorrect" };
const cases = [
  // A planner ceiling larger than addressable memory still sends just the
  // measured prompt. The guest applies its wire limit to that request.
  { name: "complete", code: 0, status: "scoped-clean", report: clean,
    options: ["--max-prompt-bytes","18446744073709551616"] },
  { name: "render-and-redact", code: 1, status: "findings", options: ["--max-priority","P2"],
    report: {...incorrect, overall_confidence: 1.2e-7, findings:[{...finding,title:"Threshold\u202e",body:"orders\nqualify\twith synthetic-pass"}]} },
  { name: "filtered", code: 1, status: "filtered", report: incorrect },
  { name: "findings", code: 1, status: "findings", report: incorrect, options: ["--max-priority", "P2"] },
  { name: "required-present", code: 0, status: "findings", report: incorrect,
    options: ["--max-priority","P2","--expect-findings","--require-finding","THE THRESHOLD","--require-finding",'"file_path": "shipping.js"'] },
  { name: "required-filtered", code: 2, status: "incomplete", report: incorrect,
    options: ["--expect-findings","--require-finding","the threshold","--require-finding","another"] },
  { name: "incomplete", code: 2, status: "incomplete", report: { ...clean, review_completion: "incomplete" } },
  { name: "committed-context", code: 0, status: "scoped-clean", report: clean,
    options: ["--source-context", "policy.md", "--source-context-file", "policy.md"] },
  { name: "failed-final-pass", code: 1, status: "reviewer_unavailable", report: clean,
    options: ["--dataset", "examples.txt", "--max-prompt-bytes", "18000"] },
];

async function review(base, scenario, producer, submitter, label) {
  const nativeProducer = producer[0] !== python;
  const parent = mkdtempSync(join(root, label + "-"));
  const handoff = join(parent, "exchange");
  const reportPath = join(parent, "report.json");
  const statusPath = join(parent, "status.json");
  const advisory=join(parent,"preflight.md");
  const preflight=scenario.preflight ? ["--preflight-output",advisory,"--preflight-repo","example/repo"] : [];
  const scope=scenario.localHead ? [] : ["--mode","branch","--base",base];
  const child = spawn(producer[0], [...producer.slice(1), ...scope,...preflight,
    "--engine", "openclaw", "--model", "fixture/reviewer", "--native-handoff", handoff,
    "--output", join(parent,"review.txt"), "--json-output", reportPath, "--status-output", statusPath, ...(scenario.options ?? [])],
    { cwd: repo, env:nativeProducer ? {...env,PATH:join(root,"native-bin")} : env, stdio: ["ignore", "pipe", "pipe"], timeout: 30000 });
  let diagnostic = "";
  for (const stream of [child.stdout, child.stderr]) {
    stream.on("data", (chunk) => { diagnostic = (diagnostic + chunk).slice(-4000); });
  }
  const closed = new Promise((ok, fail) => {
    child.once("error", fail);
    child.once("close", (code) => ok(code));
  });
  const prompts = [];
  try {
    for (let pass = 1; ; pass++) {
      const requestFile = join(handoff, pass + ".request.json");
      while (!existsSync(requestFile)) {
        const closedEarly = await Promise.race([closed.then(() => true), delay(25, false)]);
        assert.ok(!closedEarly, diagnostic);
      }
      const request = JSON.parse(readFileSync(requestFile));
      assert.equal(request.protocol, "autoreview-exec-v1");
      assert.equal(request.pass, pass);
      assert.equal(request.admitted_model, true);
      assert.equal(request.prompt_sha256, digest(request.prompt));
      assert.equal(request.prompt_bytes, Buffer.byteLength(request.prompt));
      if (scenario.name === "committed-context") {
        assert.equal(request.prompt.split("committed fixture policy").length - 1, 2);
        assert.ok(!request.prompt.includes("uncommitted replacement policy"));
        assert.match(request.prompt, /blob=[a-f0-9]{40} mode=100644; context only/);
      }
      if (scenario.localHead) {
        const scope = `local base "${scenario.localHead}" -> index -> working tree (1 staged, 2 unstaged, 1 untracked)`;
        assert.ok(request.prompt.startsWith(scope), "automatic review must bind the checkout HEAD and each changed layer");
        assert.match(request.prompt, /total >= 120/);
      }
      prompts.push(request.prompt_sha256);
      const last = pass === request.passes;
      const failed = last && scenario.name === "failed-final-pass";
      if (failed) assert.ok(pass > 1, "scenario requires a successful earlier pass");
      const output = JSON.stringify({ ok: true, status: "ok", provider: "fixture", model: "reviewer",
        final: JSON.stringify(scenario.report) });
      const spool = join(parent, `exchange.${request.run_id}.${pass}.response.json`);
      writeFileSync(spool, JSON.stringify({ run_id: request.run_id, pass,
        prompt_sha256: request.prompt_sha256, status: failed ? "failed" : "done", output: failed ? null : output }));
      execFileSync(submitter[0], [...submitter.slice(1), "--native-submit", handoff, spool],
        { cwd: repo, env, timeout: 10000, stdio: ["ignore", "pipe", "pipe"] });
      assert.ok(!existsSync(spool));
      if (last) break;
    }
    const code = await closed;
    assert.equal(code, scenario.code, diagnostic);
    const status = JSON.parse(readFileSync(statusPath));
    assert.equal(status.status, scenario.status);
    assert.equal(status.exit_code, code);
    assert.equal(status.report_produced, existsSync(reportPath));
    assert.equal(status.report_produced, scenario.status !== "reviewer_unavailable");
    if (nativeProducer) {
      const {build, reviewed_scope: scope} = status;
      if (scenario.executeOnly) assert.ok(!Object.hasOwn(status, "build"));
      else assert.equal(build.executable_sha256, nativeDigest);
      assert.equal(scope.mode, scenario.localHead ? "local" : "branch");
      assert.equal(scope.base, scenario.localHead ?? base);
      assert.equal(scope.head, scenario.localHead ? null :
        execFileSync("git", ["rev-parse", "HEAD"], { cwd: repo, env, encoding: "utf8" }).trim());
      assert.match(scope.source_evidence_sha256, /^[a-f0-9]{64}$/);
      if (scenario.evidenceDigest) assert.equal(scope.source_evidence_sha256, scenario.evidenceDigest);
    }
    const report = existsSync(reportPath) ? JSON.parse(readFileSync(reportPath)) : null;
    const artifacts=report ? ["report.json","review.txt","status.json"] : ["status.json"];
    let advisoryText=null;
    if(scenario.preflight) {
      artifacts.push("preflight.md");
      const text=readFileSync(advisory,"utf8");
      const version="source-"+digest(readFileSync(producer[0]===binary ? binary : helper)).slice(0,12);
      assert.ok(text.startsWith("<!-- openclaw-preflight:v1\n") && text.endsWith("\n-->"));
      const block=JSON.parse(text.split("\n")[1]);
      assert.equal(block.base,base);assert.equal(block.repo,"example/repo");assert.equal(block.tool.version,version);
      assert.equal(block.completion,scenario.status==="incomplete"?"partial":"complete");
      advisoryText=text.replace(version,"source-<qualified-producer>");
    }
    assert.deepEqual(readdirSync(parent).sort(),artifacts.sort());
    const human = report ? readFileSync(join(parent,"review.txt"),"utf8") : null;
    if (scenario.name === "render-and-redact") {
      assert.ok(!JSON.stringify(report).includes("synthetic-pass"));
      assert.match(human,/\\u202e/); assert.match(human,/\\x09with \[REDACTED\]/);
    }
    return { code, prompts, status, report, human, advisoryText };
  } finally {
    if (child.exitCode === null && child.signalCode === null) child.kill();
    await closed;
  }
}

async function qualifyAllocation(base, git) {
  const getIdentity = "import json,runpy,sys\nfrom pathlib import Path\nm=runpy.run_path(sys.argv[1])\nwith m['capture_storage'](Path.cwd()):\n b=m['branch_bundle'](Path.cwd(),sys.argv[2]); print(m['text_digest'](b.text))";
  const bundle = execFileSync(python,["-I","-B","-c",getIdentity,helper,base], {cwd:repo,env,encoding:"utf8"}).trim();
  const directory=join(repo,".review");
  mkdirSync(directory);
  try {
    const batches = ["owner","integration"].map(kind=>({name:kind,kind,changes:["shipping.js"],contexts:["policy.md"],obligations:[kind+" must verify the frozen threshold."]}));
    writeFileSync(join(directory,"batches.json"),JSON.stringify({version:1,base,head:git("rev-parse","HEAD"),bundle_sha256:bundle,
      contexts:[{path:"policy.md",mode:"100644",blob:git("rev-parse","HEAD:policy.md")}], batches}));
    const scenario = {name:"allocated",options:["--review-batches",".review/batches.json"],code:0,status:"scoped-clean",report:clean};
    const old = await review(base,scenario,oracle,[binary],"legacy-assignment");
    const current = await review(base,scenario,[binary],oracle,"native-assignment");
    const summaries = [old,current].map(result=>{
      const receipt=result.report.review_allocation;
      assert.deepEqual(receipt.batches.map(b=>b.prompt_sha256),result.prompts);
      assert.deepEqual(receipt.batches.map(b=>b.review_completion),["complete","complete"]);
      return {...receipt,batches:receipt.batches.map(({prompt_sha256,prompt_bytes,...fields})=>fields)};
    });
    assert.deepEqual(summaries[1],summaries[0]);
    console.log("allocated guest: two owned prompts, both producer/submitter pairings, release-matched coverage");
  } finally { rmSync(directory,{recursive:true,force:true}); }
}

try {
  mkdirSync(repo);
  mkdirSync(join(root,"native-bin"));
  const gitExec=execFileSync("git",["--exec-path"],{encoding:"utf8"}).trim();
  const gitBin=[gitExec,...process.env.PATH.split(delimiter)].map(d=>join(d,"git")).find(existsSync);
  symlinkSync(realpathSync(gitBin),join(root,"native-bin/git"));
  const git = (...args) => execFileSync("git", ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
    "-c", "commit.gpgSign=false", ...args], { cwd: repo, env, encoding: "utf8" }).trimEnd();
  git("init", "-q");
  writeFileSync(join(repo, "shipping.js"), "export const free = total => total >= 100;\n");
  writeFileSync(join(repo, "policy.md"), "committed fixture policy\n");
  git("add", ".");
  git("commit", "-qm", "inclusive threshold");
  const base = git("rev-parse", "HEAD");
  writeFileSync(join(repo, "shipping.js"), "export const free = total => total > 100;\n");
  git("commit", "-qam", "change threshold");
  if (referenceRelease(helper) === "v0.12.0") await qualifyAllocation(base,git);
  if (!allocationOnly) {
  const cleanPatch = execFileSync("git", [
    "-c", "diff.suppressBlankEmpty=false", "diff-tree", "--no-ext-diff",
    "--no-textconv", "--no-renames", "--no-color", "--no-abbrev", "--submodule=short",
    "--ignore-submodules=none", "--root", "--no-commit-id", "-r",
    "--patch", "--text", "--unified=3", "--diff-algorithm=myers",
    "--end-of-options", base, "HEAD", "--", "shipping.js",
  ], { cwd: repo, env });
  const evidenceDigest = digest(cleanPatch);
  if (process.platform === "linux" && process.getuid() !== 0) {
    const executeOnly = join(root, "autoreview-execute-only");
    copyFileSync(binary, executeOnly);
    chmodSync(executeOnly, 0o100);
    assert.throws(() => readFileSync(executeOnly), {code: "EACCES"});
    const scenario = { ...cases[0], name: "execute-only", executeOnly: true, evidenceDigest };
    await review(base, scenario, [executeOnly], [binary], "native-execute-only");
    const advisory = join(root, "unreadable-build-advisory");
    const exportResult = spawnSync(executeOnly, [
      "--mode", "branch", "--base", base, "--engine", "openclaw", "--preflight-repo", "example/repo",
      "--preflight-output", advisory, "--native-handoff", join(root, "unreadable-build-exchange"),
    ], { cwd: repo, env: { ...env, PATH: join(root, "native-bin") }, encoding: "utf8", timeout: 10000 });
    assert.equal(exportResult.status, 1);
    assert.match(exportResult.stderr, /permission denied/i);
    assert.ok(!existsSync(advisory));
  }
  for(const scenario of [
    {name:"preflight",preflight:true,code:0,status:"scoped-clean",report:clean},
    {name:"preflight-incomplete",preflight:true,code:2,status:"incomplete",report:clean,options:["--require-finding","threshold"]},
  ]) {
    const reference=await review(base,scenario,oracle,oracle,"legacy-export");
    const candidate=await review(base,scenario,[binary],[binary],"native-export");
    assert.equal(candidate.advisoryText,reference.advisoryText);
  }
  writeFileSync(join(repo, "policy.md"), "uncommitted replacement policy with different length\n");
  // This input fits the review budget in UTF-8, but its escaped guest request
  // exceeds the transport limit. Neither producer may publish the exchange.
  writeFileSync(join(repo,"large-context.txt"),"é".repeat(670_000));
  for (const producer of [oracle,[binary]]) {
    const exchange = join(root,"oversized-exchange");
    const proof = spawnSync(producer[0],[...producer.slice(1),"--mode","branch","--base",base,
      "--engine","openclaw","--native-handoff",exchange,"--prompt-file","large-context.txt",
      "--max-prompt-bytes","5242880"],{cwd:repo,env,encoding:"utf8",timeout:30000});
    assert.equal(proof.status,1,proof.stderr);
    assert.match(proof.stderr,/native handoff request 1\/1 exceeds 4000000 bytes/);
    assert.ok(!existsSync(exchange),"oversized guest request published an exchange");
  }
  rmSync(join(repo,"large-context.txt"));
  writeFileSync(join(repo, "examples.txt"), Array.from({ length: 2000 }, (_, i) =>
    `Example ${i}: totals exactly equal to 100 qualify.\n`).join(""));
  for(const producer of [oracle,[binary]]) {
    const advisory=join(root,"dirty-export.md");writeFileSync(advisory,"stale");
    const proof=spawnSync(producer[0],[...producer.slice(1),"--mode","branch","--base",base,"--engine","openclaw","--native-handoff",join(root,"dirty-exchange"),"--preflight-output",advisory,"--preflight-repo","example/repo"],{cwd:repo,env,encoding:"utf8",timeout:10000});
    assert.notEqual(proof.status,0);assert.equal(existsSync(advisory),false,proof.stderr);
    assert.equal(existsSync(join(root,"dirty-exchange")),false);
  }
  const localCase = {name:"auto-local",localHead:git("rev-parse","HEAD"),code:0,status:"scoped-clean",report:clean};
  // Only the staged version contains the defect; the working copy restores
  // the old threshold. Omitted mode must prepare the local review.
  writeFileSync(join(repo,"shipping.js"), "export const free = total => total >= 120;\n");
  git("add","shipping.js");
  writeFileSync(join(repo,"shipping.js"), "export const free = total => total > 100;\n");
  const local=await review(base,localCase,[binary],[binary],"auto-local");
  assert.equal(local.status.status,"scoped-clean");
  git("restore","--source","HEAD","--staged","--worktree","shipping.js");
  for (const scenario of cases) {
    if (scenario.name === "complete") scenario.evidenceDigest = evidenceDigest;
    const legacy = await review(base, scenario, oracle, oracle, "legacy");
    const native = await review(base, scenario, oracle, [binary], "native-submit");
    assert.deepEqual(native,legacy,scenario.name);
    const guest=await review(base,scenario,[binary],oracle,"native-prepare");
    const both=await review(base,scenario,[binary],[binary],"native-both");
    assert.deepEqual(both,guest,scenario.name);
    const {build, reviewed_scope, ...incumbentStatus} = guest.status;
    assert.deepEqual(incumbentStatus,legacy.status,scenario.name);
    assert.deepEqual(guest.report,legacy.report,scenario.name);
    assert.equal(guest.human,legacy.human,scenario.name);
    console.log(`${scenario.name}: ${native.prompts.length} passes, status ${native.status.status}, exit ${native.code}`);
  }
  }
} finally {
  rmSync(root, { recursive: true, force: true });
}
