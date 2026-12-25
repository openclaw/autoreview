import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { verifyTarget, verifyDesktopHost, verifyDesktopReceipt } from "./manifest.mjs";

const [directory, codex, claude, git, output] = process.argv.slice(2);
assert.ok(directory && codex && claude && git && output);
assert.deepEqual([process.platform, process.arch], ["win32", "x64"]);
const execute = (label, binary, args, timeout = 30000) => {
  const result = spawnSync(binary, args, { encoding: "utf8", timeout, maxBuffer: 4_000_000 });
  // Vendor output can contain private fixture paths. Only the successful,
  // schema-checked operator reports belong in public release evidence.
  assert.ok(
    !result.error && result.status === 0,
    label + " failed; no desktop admission receipt written",
  );
  return result.stdout;
};
const sha = (file) => createHash("sha256").update(readFileSync(file)).digest("hex");
const dir = resolve(directory);
const m = verifyTarget(dir, process.env.REVISION, process.env.VERSION, "win32-x64");
assert.deepEqual(m.qualification, { run_id: process.env.RUN_ID, attempt: process.env.ATTEMPT });
assert.equal(m.git_tag_object, undefined);
assert.match(process.env.TAG_OBJECT, /^[a-f0-9]{40}$/);
const runner = JSON.parse(
  execute(
    "Windows client identity",
    join(process.env.SystemRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe"),
    [
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      "$ErrorActionPreference='Stop'; $o=Get-CimInstance Win32_OperatingSystem; [ordered]@{label='autoreview-windows-11-x64';product_type=[int]$o.ProductType;cpu_architectures=@(Get-CimInstance Win32_Processor | ForEach-Object {[int]$_.Architecture});os_version=$o.Version;build_number=$o.BuildNumber;os_64bit=[Environment]::Is64BitOperatingSystem} | ConvertTo-Json -Compress",
    ],
  ),
);
// Win32_Processor identifies the native CPU even when a process is emulated.
// Node reports this operator process's architecture without depending on PowerShell's CLR.
runner.process_architecture = process.arch;
verifyDesktopHost(runner);
const target = m.targets.find((t) => t.platform === "win32-x64");
const root = mkdtempSync(join(tmpdir(), "autoreview-desktop-"));
let receipt;
try {
  execute("archive extraction", join(process.env.SystemRoot, "System32", "tar.exe"), [
    "-xzf",
    join(dir, target.archive.filename),
    "-C",
    root,
  ]);
  const native = join(root, "autoreview.exe");
  assert.equal(sha(native), target.executable.sha256);
  const build = JSON.parse(execute("native build identity", native, ["--build-info"]));
  assert.deepEqual(build, {
    name: "autoreview",
    version: m.version,
    source_revision: m.source_revision,
    target: target.target,
    executable_sha256: target.executable.sha256,
    os: "windows",
    arch: "x86_64",
  });
  const skill = JSON.parse(
    execute("archive skill identity", native, [
      "skill",
      "verify",
      "--dir",
      join(root, "skills", "autoreview"),
    ]),
  );
  assert.deepEqual(skill.files, target.skill);
  const operators = execute(
    "isolated Codex and Claude operators",
    process.execPath,
    [
      resolve("scripts/check-operator-skill.mjs"),
      native,
      resolve(codex),
      resolve(claude),
      resolve(git),
    ],
    240000,
  )
    .trim()
    .split(/\r?\n/)
    .map((line) => JSON.parse(line));
  receipt = {
    schema_version: 1,
    repository: m.repository,
    workflow: ".github/workflows/release.yml",
    source_revision: m.source_revision,
    version: m.version,
    git_tag_object: process.env.TAG_OBJECT,
    qualification: m.qualification,
    release: { run_id: process.env.GITHUB_RUN_ID, attempt: process.env.GITHUB_RUN_ATTEMPT },
    archive: target.archive,
    ci_manifest_sha256: sha(join(dir, "release-manifest.json")),
    ci_provenance_sha256: sha(join(dir, "ci-provenance.jsonl")),
    build,
    skill: skill.files,
    runner,
    operators,
  };
  verifyDesktopReceipt(
    receipt,
    {
      ...m,
      git_tag_object: receipt.git_tag_object,
      ci_manifest_sha256: receipt.ci_manifest_sha256,
    },
    receipt.release,
    dir,
  );
} finally {
  rmSync(root, { recursive: true, force: true });
  assert.ok(!existsSync(root), "desktop archive fixture retained");
}
writeFileSync(output, JSON.stringify(receipt, null, 2) + "\n", { flag: "wx" });
console.log("Windows 11 x64 desktop admission: both isolated operators passed and cleaned up");
