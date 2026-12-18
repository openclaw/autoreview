import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

// Compare candidate builds on the same host. RSS describes the submitter
// alone. Elapsed time includes spawning it via the platform's time utility.
const executables = process.argv.slice(2).map((path) => resolve(path));
assert.ok(executables.length && ["linux", "darwin"].includes(process.platform),
  "usage on Linux or macOS: node scripts/measure-handoff.mjs <binary> [comparison-binary]");
const mac = process.platform === "darwin";
const timing = mac ? ["-l"] : ["-f", "rss-kib=%M"];
const run = "a".repeat(32);
const identity = {run_id: run, pass: 1, prompt_sha256: "b".repeat(64)};
const request = JSON.stringify({...identity, prompt: 'B"'.repeat(1300000)});
const response = JSON.stringify({...identity, status: "done", output: 'A"'.repeat(656000)});

function measure(binary) {
  const parent = mkdtempSync(join(tmpdir(), "autoreview-measure-"));
  try {
    const dir = join(parent, "exchange");
    mkdirSync(dir, {mode: 0o700});
    writeFileSync(join(dir, ".lock"), "");
    writeFileSync(join(dir, "1.request.json"), request);
    const spool = join(parent, `exchange.${run}.1.response.json`);
    writeFileSync(spool, response);
    const start = performance.now();
    const child = spawnSync("/usr/bin/time", [...timing, binary, "--native-submit", dir, spool],
      {encoding: "utf8", timeout: 10000});
    const elapsed = performance.now() - start;
    assert.equal(child.status, 0, child.error?.message || child.stderr);
    assert.equal(readFileSync(join(dir, "1.result.json"), "utf8"), response);
    assert.equal(JSON.parse(readFileSync(join(dir, "1.ready"))).bytes, Buffer.byteLength(response));
    const match = child.stderr.match(mac ? /(\d+)\s+maximum resident set size/ : /rss-kib=(\d+)/);
    assert.ok(match, "time utility did not return peak RSS");
    return { elapsed_ms: elapsed, rss_bytes: Number(match[1]) * (mac ? 1 : 1024) };
  } finally {
    rmSync(parent, {recursive: true, force: true});
  }
}

const samples = executables.map(() => []);
for (let round = 0; round <= 6; round++) {
  // Alternate the order to reduce bias from warming the disk or host load.
  for (let index = 0; index < executables.length; index++) {
    const slot = round % 2 ? executables.length - index - 1 : index;
    const sample = measure(executables[slot]);
    if (round) samples[slot].push(sample);
  }
}
function distribution(values) {
  const sorted = values.toSorted((a, b) => a - b);
  return {min: sorted[0], median: (sorted[2] + sorted[3]) / 2, max: sorted[5]};
}
for (const [index, group] of samples.entries()) {
  console.log(JSON.stringify({binary: index + 1, request_bytes: Buffer.byteLength(request),
    result_bytes: Buffer.byteLength(response), samples: group.length,
    elapsed_ms: distribution(group.map((s) => s.elapsed_ms)),
    peak_rss_bytes: distribution(group.map((s) => s.rss_bytes))}));
}
