import assert from "node:assert/strict";
import {execFileSync, spawn} from "node:child_process";
import {once} from "node:events";
import {closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync,
  readdirSync, realpathSync, rmSync, symlinkSync, writeFileSync, writeSync} from "node:fs";
import {tmpdir} from "node:os";
import {basename, join} from "node:path";
import {fileURLToPath} from "node:url";

const [binary, gitArg, ...sizes] = process.argv.slice(2);
assert.ok(binary && gitArg && sizes.length, "expected native binary, Git, and MiB per side");
const native = realpathSync(binary), git = realpathSync(gitArg);
const root = mkdtempSync(join(tmpdir(), "autoreview-scale-"));
const repo = join(root, "repo"), bin = join(root, "bin"), scratch = join(root, "runtime");
const receipts = join(root, "receipts"), report = join(root, "report"), status = join(root, "status");
const fixture = join(bin, "scale-review");

// Linux exposes independent high-water marks for the reviewer driver and its
// children. Short-lived children may exit between samples. Report sampled peaks.
function memory(pid, peak, parent = true) {
  try {
    const state = readFileSync(`/proc/${pid}/status`, "utf8");
    const rss = Number(state.match(/^VmHWM:\s*(\d+) kB$/m)?.[1]) * 1024;
    const key = parent ? "parent" : "child";
    if (rss > peak[key]) peak[key] = rss;
    const children = readFileSync(`/proc/${pid}/task/${pid}/children`, "utf8").trim();
    if (children) for (const child of children.split(/\s+/)) memory(Number(child), peak, false);
  } catch (error) {
    if (!["ENOENT", "ESRCH"].includes(error.code)) throw error;
  }
}

function writeSide(label, mib) {
  const row = label.padEnd(127, "x") + "\n";
  const block = Buffer.from(row.repeat(8192));
  const fd = openSync(join(repo, "source.txt"), "w");
  try {
    for (let i = 0; i < mib; i++) {
      let offset = 0;
      while (offset < block.length) offset += writeSync(fd, block, offset, block.length - offset);
    }
  } finally {closeSync(fd);}
}

try {
  for (const dir of [repo, bin, scratch, join(root, "home")]) mkdirSync(dir);
  symlinkSync(git, join(bin, basename(gitArg)));
  execFileSync("rustc", ["--crate-name", "scale_review",
    fileURLToPath(new URL("./fixtures/scale-review-cli.rs", import.meta.url)), "-O", "-o", fixture],
    {env:{...process.env, SCALE_RECEIPTS:receipts}});
  const env = {PATH:bin, HOME:join(root,"home"), TMPDIR:scratch, LANG:"C",
    GIT_CONFIG_NOSYSTEM:"1", GIT_CONFIG_GLOBAL:"/dev/null", CODEX_API_KEY:"fixture"};
  const runGit = (...args) => execFileSync(git, ["-c","user.name=Fixture",
    "-c","user.email=fixture@example.invalid","-c","commit.gpgSign=false",...args],
    {cwd:repo, env, encoding:"utf8"}).trim();
  runGit("init", "--quiet", "--template=");
  writeFileSync(join(repo, "evidence.txt"), "Synthetic contract: preserve every changed source line.\n");
  runGit("add", "--", "evidence.txt");
  for (const size of sizes.map(Number)) {
    assert.ok(Number.isInteger(size) && size >= 1 && size <= 64);
    writeSide("before ", size);
    runGit("add","--","source.txt"); runGit("commit","-qm","base");
    const base = runGit("rev-parse", "HEAD");
    writeSide("after ", size); runGit("commit", "-qam", "candidate");
    rmSync(receipts,{force:true}); rmSync(report,{force:true}); rmSync(status,{force:true});
    const start = performance.now();
    const child = spawn(native, ["--mode","branch","--base",base,"--engine","codex",
      "--codex-bin",fixture,"--dataset","evidence.txt","--json-output",report,"--status-output",status], {env,cwd:repo,stdio:["ignore","ignore","pipe"]});
    let stderr = "", firstMs = null;
    const peak = {parent:0, child:0};
    child.stderr.setEncoding("utf8").on("data", text => {stderr += text;});
    const timer = setInterval(() => {
      if (process.platform === "linux") memory(child.pid, peak);
      if (firstMs === null && existsSync(receipts)) firstMs = Math.round(performance.now() - start);
    }, 10);
    let code;
    try { [code] = await once(child,"close"); } finally {clearInterval(timer);}
    assert.equal(code, 0, stderr);
    const passes = readFileSync(receipts,"utf8").trim().split("\n").map(row => row.split(" ").map(Number));
    const result = JSON.parse(readFileSync(report));
    assert.equal(result.review_status,"scoped-clean");
    const terminal = JSON.parse(readFileSync(status));
    assert.equal(terminal.report_produced,true);
    assert.equal(terminal.usage.attempts,passes.length);
    const sum = col => passes.reduce((n, p) => n + p[col], 0);
    const perSide = size * 1048576;
    assert.equal(sum(1) * 128, perSide); assert.equal(sum(2) * 128, perSide);
    assert.deepEqual(readdirSync(scratch), []);
    if (process.platform === "linux") {
      assert.ok(peak.parent > 0 && peak.child > 0);
      // The original six x64 Linux measurements peaked below 4.5 MB for
      // the native parent. Allow allocator and toolchain variation. Git's
      // independently reported working set grows with the size of its diff.
      assert.ok(peak.parent <= 16 * 1024 * 1024,`native parent peak RSS ${peak.parent} exceeds 16 MiB`);
    }
    console.log(JSON.stringify({source_bytes:perSide * 2, spool_bytes:Number(stderr.match(/(\d+) frozen bytes/)[1]),
      delivered_bytes:sum(0), passes:passes.length, first_receipt_ms:firstMs, elapsed_ms:Math.round(performance.now()-start),
      sampled_parent_peak_rss_bytes:peak.parent || null, sampled_child_peak_rss_bytes:peak.child || null,
      scope:"ordinary branch review with a deterministic consumer and one intact dataset"}));
  }
} finally {rmSync(root,{force:true,recursive:true});}
