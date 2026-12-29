import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join, resolve } from "node:path";

const binary = resolve(process.argv[2]);
const root = realpathSync(mkdtempSync(join(tmpdir(), "autoreview-guest-cli-")));
const repo = join(root, "repo");
const bin = join(root, "bin");
const env = { HOME: root, PATH: bin, LC_ALL: "C", TMPDIR: root };
const git = (...args) => execFileSync("git", ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgSign=false", ...args], {cwd:repo, env, encoding:"utf8"}).trimEnd();
const cli = (args, input) => {
  const child = spawn(binary, args, {cwd:repo, env, stdio:["pipe","pipe","pipe"],timeout:15000});
  child.stdin.end(input);
  let stdout = "", stderr = "";
  child.stdout.setEncoding("utf8").on("data", data => { stdout += data; });
  child.stderr.setEncoding("utf8").on("data", data => { stderr += data; });
  const done = new Promise((ok, reject) => {
    child.once("error", reject);
    child.once("close", (code, signal) => ok({code,signal,stdout,stderr}));
  });
  return {child,done};
};
const clean = { findings: [], overall_correctness: "patch is correct", overall_explanation: "Reviewed the change.", overall_confidence: 1, review_completion: "complete" };
async function exercise(label, options, act) {
  const dir = join(root, label);
  const owner = cli(["guest", "run", dir, ...options]);
  const reader = cli(["guest", "request", dir, "1"]);
  try {
    const request = await Promise.race([reader.done, owner.done.then(r => { throw Error("owner exited before request: " + r.stderr); })]);
    assert.equal(request.code, 0, request.stderr);
    const pass = JSON.parse(request.stdout);
    assert.equal(pass.prompt_sha256, createHash("sha256").update(pass.prompt).digest("hex"));
    assert.equal(pass.prompt_bytes, Buffer.byteLength(pass.prompt));
    assert.equal(pass.timeout_owner, "host");
    const reply = (model, actual) => cli(["guest", "respond", dir, "1"], JSON.stringify({
      run_id:pass.run_id, pass:1, prompt_sha256:pass.prompt_sha256, status:"done", model,
      output:JSON.stringify({ok:true,status:"ok",provider:"fixture",model:actual,final:JSON.stringify(clean)}),
    })).done;
    await act(pass, reply, owner.child);
    const result = await owner.done;
    assert.equal(result.signal, null, result.stderr);
    const envelope = JSON.parse(result.stdout);
    assert.equal(envelope.code, result.code);
    assert.ok(!existsSync(dir), "completed operation retains its private directory");
    return envelope;
  } finally {
    for (const process of [reader, owner]) {
      if (process.child.exitCode === null && process.child.signalCode === null) process.child.kill("SIGTERM");
      await process.done;
    }
  }
}
try {
  mkdirSync(repo); mkdirSync(bin);
  const gitExec = execFileSync("git", ["--exec-path"], {encoding:"utf8"}).trim();
  const gitPath = [gitExec, ...process.env.PATH.split(delimiter)].map(p => join(p,"git")).find(existsSync);
  symlinkSync(realpathSync(gitPath),join(bin,"git"));
  git("init","-qb","main");
  writeFileSync(join(repo,"x.js"),"export default 1;\n");
  writeFileSync(join(repo,"context.md"),"base evidence\n");
  git("add","."); git("commit","-qm","base");
  const base = git("rev-parse","HEAD");
  git("update-ref","refs/remotes/origin/main","HEAD");
  git("update-ref","refs/remotes/origin/release","HEAD");
  git("switch","-qc","fixture");
  writeFileSync(join(repo,"x.js"),"export default 2;\n"); git("commit","-qam","candidate");
  const head = git("rev-parse","HEAD");
  git("config","diff.algorithm","histogram");
  git("worktree","add","-q","--detach",join(repo,"child"),"HEAD");
  writeFileSync(join(repo,"child","independent.txt"),"child-only content\n");
  for (const [route, timeoutArgument, expectedSeconds] of [
    ["fallback", "2.5", 2.5], ["pr-base", "2.5", 2.5],
    ["sub-nanosecond", "1e-12", 1e-12], ["large-timeout", "1e20", 1e20],
  ]) {
    if (route === "pr-base") {
      writeFileSync(join(bin,"gh"),"#!/bin/sh\nprintf '%s\\n' release\n"); chmodSync(join(bin,"gh"),0o755);
      git("update-ref","refs/remotes/origin/main","HEAD");
    }
    const outcome = await exercise(route, ["--engine-timeout-seconds", timeoutArgument], async (request,reply) => {
      assert.ok(request.prompt.startsWith(`branch merge-base ${base}..HEAD ${head}.`), "guest review must bind the selected branch range");
      assert.match(request.prompt,/export default 2/);
      assert.ok(!request.prompt.includes("child-only content"));
      assert.equal(request.engine_timeout_seconds, expectedSeconds);
      const submitted = await reply("fixture/selected","selected");
      assert.equal(submitted.code,0,submitted.stderr);
    });
    assert.equal(outcome.status.status,"scoped-clean");
    assert.deepEqual(outcome.status.effective_models,["fixture/selected"]);
    assert.ok(!Object.hasOwn(outcome.status, "build") && !Object.hasOwn(outcome.status, "reviewed_scope"));
  }
  git("config","--unset","diff.algorithm");
  const mutated = await exercise("context-mutation", ["--mode","commit","--source-context","context.md"], async (pass,reply) => {
    assert.match(pass.prompt,/# Source context: "context.md"/);
    writeFileSync(join(repo,"context.md"),"replaced while waiting\n");
    assert.equal((await reply("fixture/selected","selected")).code,0);
  });
  assert.equal(mutated.status.reason,"source_changed"); assert.equal(mutated.report,null);
  git("restore","context.md");
  const denied = await exercise("mismatched-model", ["--mode","commit"], async (_p,reply) => {
    const submitted = await reply("fixture/selected","other");
    assert.equal(submitted.code,0,submitted.stderr);
  });
  assert.equal(denied.status.reason,"invalid_report"); assert.equal(denied.report,null);
  const cancelled = await exercise("cancel", ["--mode","commit"], async (_p,_reply,child) => child.kill("SIGTERM"));
  assert.equal(cancelled.code,143); assert.equal(cancelled.status.status,"interrupted"); assert.equal(cancelled.report,null);
  git("switch","-q","main");
  const none = await cli(["guest","run",join(root,"no-target")]).done;
  assert.match(none.stderr,/no review target: clean main/);
  assert.equal(JSON.parse(none.stdout).report,null);
  const privateParent = join(root,"private");
  mkdirSync(privateParent,{mode:0o700});
  const collision = await cli(["--mode","commit","--engine","openclaw","--native-handoff",join(privateParent,"réview"),"--json-output",join(privateParent,"re\u0301view")]).done;
  assert.match(collision.stderr,/outside --native-handoff/);
  assert.ok(!existsSync(join(privateParent,"réview")));
  console.log("Python-free guest run/request/respond: inferred PR and fallback branches, linked child, effective model, failure and interruption passed");
} finally {
  rmSync(root,{recursive:true,force:true});
}
