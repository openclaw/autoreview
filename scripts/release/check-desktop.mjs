import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  assemble,
  bindTag,
  targets,
  verify,
  verifyDesktopReceipt,
  verifyRelease,
  verifyTarget,
  verifyServerMxcRefusal,
} from "./manifest.mjs";

const root = mkdtempSync(join(tmpdir(), "autoreview-desktop-contract-"));
const revision = "a".repeat(40),
  tag = "b".repeat(40),
  version = "0.0.0-test";
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const write = (path, bytes) => {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, bytes);
};
const json = (path, value) => write(path, JSON.stringify(value, null, 2) + "\n");
const descriptor = (dir, filename) => ({
  filename,
  sha256: digest(readFileSync(join(dir, filename))),
});
const tar = (output, source, files) =>
  execFileSync(
    process.platform === "win32" ? join(process.env.SystemRoot, "System32", "tar.exe") : "tar",
    ["-czf", output, "-C", source, ...files],
  );
try {
  const input = join(root, "qualified"),
    output = join(root, "candidate");
  const common = join(root, "common"),
    crate = "openclaw-autoreview-" + version;
  const lock = "synthetic lock\n",
    skill = "---\nname: autoreview\n---\nSynthetic operator contract.\n";
  const crateFiles = [".cargo_vcs_info.json", "Cargo.lock", "skills/autoreview/SKILL.md"];
  json(join(common, crate, crateFiles[0]), { git: { sha1: revision, dirty: false } });
  write(join(common, crate, crateFiles[1]), lock);
  write(join(common, crate, crateFiles[2]), skill);
  const crateTar = join(common, crate + ".crate");
  tar(
    crateTar,
    common,
    crateFiles.map((file) => crate + "/" + file),
  );
  json(join(common, "package/package.json"), {
    name: "@openclaw/autoreview",
    version,
    bin: { autoreview: "autoreview.cjs" },
    optionalDependencies: Object.fromEntries(
      targets.map(([, platform]) => ["@openclaw/autoreview-" + platform, version]),
    ),
  });
  write(join(common, "package/autoreview.cjs"), "synthetic wrapper");
  write(join(common, "package/LICENSE"), "synthetic license");
  const wrapper = "openclaw-autoreview-" + version + ".tgz";
  tar(join(common, wrapper), common, [
    "package/package.json",
    "package/autoreview.cjs",
    "package/LICENSE",
  ]);
  for (const [runner, platform, target] of targets) {
    const dir = join(input, "packages-" + runner),
      contents = join(root, platform);
    const exe = platform.startsWith("win32") ? "autoreview.exe" : "autoreview";
    const binary = "synthetic executable " + target;
    const files = {
      "SKILL.md": skill,
      "scripts/autoreview.ps1": "launcher",
      "scripts/test-review-harness": "harness",
      "scripts/test-review-harness.ps1": "harness",
      ["scripts/" + exe]: binary,
    };
    const skillReceipt = {
      schema_version: 1,
      entrypoint: "scripts/" + exe,
      files: Object.fromEntries(Object.entries(files).map(([k, v]) => [k, digest(v)])),
      build: { version, target, source_revision: revision, executable_sha256: digest(binary) },
    };
    write(join(dir, exe), binary);
    write(join(contents, exe), binary);
    for (const name of ["LICENSE", "README.md", "SPEC.md"])
      write(join(contents, name), "synthetic " + name);
    for (const [name, value] of Object.entries(files))
      write(join(contents, "skills/autoreview", name), value);
    json(join(contents, "skills/autoreview/skill.json"), skillReceipt);
    const archive = "autoreview-" + version + "-" + platform + ".tar.gz";
    tar(join(dir, archive), contents, [exe, "LICENSE", "README.md", "SPEC.md", "skills"]);
    const [os, arch] = platform.split("-");
    const pkg = "openclaw-autoreview-" + platform + "-" + version + ".tgz";
    json(join(contents, "package/package.json"), {
      name: "@openclaw/autoreview-" + platform,
      version,
      os: [os],
      cpu: [arch],
      ...(os === "linux" ? { libc: ["glibc"] } : {}),
    });
    write(join(contents, "package/bin", exe), binary);
    write(join(contents, "package/LICENSE"), "synthetic license");
    tar(join(dir, pkg), contents, [
      "package/package.json",
      "package/bin/" + exe,
      "package/LICENSE",
    ]);
    copyFileSync(crateTar, join(dir, crate + ".crate"));
    copyFileSync(join(common, wrapper), join(dir, wrapper));
    json(join(dir, "qualification.json"), {
      schema_version: 1,
      platform,
      target,
      version,
      source_revision: revision,
      lock_sha256: digest(lock),
      skill: skillReceipt,
      executable: descriptor(dir, exe),
      archive: descriptor(dir, archive),
      npm_platform: descriptor(dir, pkg),
      npm_wrapper: descriptor(dir, wrapper),
      crate: descriptor(dir, crate + ".crate"),
    });
  }
  process.env.GITHUB_RUN_ID = "123";
  process.env.GITHUB_RUN_ATTEMPT = "2";
  const manifest = assemble(input, output, revision, version, digest(lock));
  verifyTarget(output, revision, version, "win32-x64");
  const targetOnly = join(root, "target-only");
  json(join(targetOnly, "release-manifest.json"), manifest);
  const windowsArchive = manifest.targets.find((t) => t.platform === "win32-x64").archive.filename;
  copyFileSync(join(output, windowsArchive), join(targetOnly, windowsArchive));
  verifyTarget(targetOnly, revision, version, "win32-x64");
  write(join(targetOnly, windowsArchive), "altered archive");
  assert.throws(() => verifyTarget(targetOnly, revision, version, "win32-x64"));
  execFileSync(
    process.execPath,
    ["scripts/release/check-manifest.mjs", input, output, revision, version, digest(lock)],
    { stdio: "inherit" },
  );
  write(join(output, "ci-provenance.jsonl"), "synthetic provenance");
  const original = readFileSync(join(output, "release-manifest.json"));
  const target = manifest.targets.find((t) => t.platform === "win32-x64");
  const release = { run_id: "456", attempt: "3" };
  const receipt = {
    schema_version: 1,
    repository: manifest.repository,
    workflow: ".github/workflows/release.yml",
    source_revision: revision,
    version,
    git_tag_object: tag,
    qualification: manifest.qualification,
    release,
    archive: target.archive,
    ci_manifest_sha256: digest(original),
    ci_provenance_sha256: digest("synthetic provenance"),
    build: {
      name: "autoreview",
      version,
      source_revision: revision,
      target: target.target,
      executable_sha256: target.executable.sha256,
      os: "windows",
      arch: "x86_64",
    },
    skill: target.skill,
    runner: {
      label: "autoreview-windows-11-x64",
      product_type: 1,
      cpu_architectures: [9],
      os_version: "10.0.26100",
      build_number: "26100",
      os_64bit: true,
      process_architecture: "x64",
    },
    operators: ["codex", "claude"].map((host) => ({
      host,
      version: host === "codex" ? "codex-cli 0.179.0" : "2.1.296 (Claude Code)",
      operator_sha256: digest("operator"),
      reviewer_sha256: digest("operator"),
      ...(host === "codex" ? { windows_sandbox: "mxc" } : {}),
      selected_directory: "." + host + "/skills/autoreview",
      selected_body_sha256: digest("Synthetic operator contract."),
      selected_skill_sha256: target.skill["SKILL.md"],
      executed_sha256: target.executable.sha256,
      tool_result: true,
      reviewer: "claude",
      review_requests: 1,
      finding: "discount.js:3",
      status: "findings",
      exit: 0,
      cleaned_up: true,
    })),
  };
  const bound = { ...manifest, git_tag_object: tag, ci_manifest_sha256: digest(original) };
  verifyDesktopReceipt(receipt, bound, release, output);
  const mutations = [
    (r) => {
      r.runner.product_type = 3;
    },
    (r) => {
      r.runner.build_number = "19045";
    },
    (r) => {
      r.runner.os_64bit = false;
    },
    (r) => {
      r.runner.process_architecture = "arm64";
    },
    (r) => {
      r.runner.cpu_architectures = [12];
    },
    (r) => {
      r.runner.label = "windows-2022";
    },
    (r) => {
      r.release.attempt = "2";
    },
    (r) => {
      r.release.run_id = "455";
    },
    (r) => {
      r.qualification.attempt = "1";
    },
    (r) => {
      r.git_tag_object = "c".repeat(40);
    },
    (r) => {
      r.source_revision = "c".repeat(40);
    },
    (r) => {
      r.version = "0.0.1";
    },
    (r) => {
      r.archive.sha256 = "0".repeat(64);
    },
    (r) => {
      r.build.executable_sha256 = "0".repeat(64);
    },
    (r) => {
      r.skill["SKILL.md"] = "0".repeat(64);
    },
    (r) => {
      r.ci_manifest_sha256 = "0".repeat(64);
    },
    (r) => {
      r.operators.pop();
    },
    (r) => {
      r.operators[0].windows_sandbox = "unelevated";
    },
    (r) => {
      r.operators[1].cleaned_up = false;
    },
    (r) => {
      r.operators[0].exit = 1;
    },
    (r) => {
      r.operators[0].tool_result = false;
    },
    (r) => {
      r.operators[0].selected_skill_sha256 = "0".repeat(64);
    },
    (r) => {
      r.operators[0].selected_body_sha256 = "0".repeat(64);
    },
    (r) => {
      r.operators[0].private_output = "not public evidence";
    },
  ];
  for (const mutate of mutations) {
    const altered = structuredClone(receipt);
    mutate(altered);
    assert.throws(() => verifyDesktopReceipt(altered, bound, release, output));
  }
  const receiptFile = join(root, "receipt.json");
  json(receiptFile, receipt);
  assert.throws(() =>
    bindTag(output, revision, version, tag, "123", "2", receiptFile, "789", "456", "4"),
  );
  assert.deepEqual(readFileSync(join(output, "release-manifest.json")), original);
  bindTag(output, revision, version, tag, "123", "2", receiptFile, "789", "456", "3");
  assert.deepEqual(readFileSync(join(output, "ci-manifest.json")), original);
  verifyRelease(output, revision, version, tag, receiptFile, "789", "456", "3");
  // A retried consumer must validate the selected successful producer, not itself.
  process.env.GITHUB_RUN_ATTEMPT = "4";
  verifyRelease(output, revision, version, tag, receiptFile, "789", "456", "3");
  process.env.GITHUB_RUN_ATTEMPT = "2";
  for (const args of [
    [tag, receiptFile, "invalid", "456", "3"],
    [tag, receiptFile, "789", "456", "4"],
    ["c".repeat(40), receiptFile, "789", "456", "3"],
  ]) {
    assert.throws(() => verifyRelease(output, revision, version, ...args));
  }
  const second = join(root, "second-candidate");
  assemble(input, second, revision, version, digest(lock));
  write(join(second, "ci-provenance.jsonl"), "synthetic provenance");
  const secondReceipt = join(root, "second-receipt.json");
  json(secondReceipt, { ...receipt, release: { run_id: "457", attempt: "1" } });
  assert.throws(() =>
    bindTag(second, revision, version, tag, "123", "2", receiptFile, "790", "457", "1"),
  );
  bindTag(second, revision, version, tag, "123", "2", secondReceipt, "790", "457", "1");
  verifyRelease(second, revision, version, tag, secondReceipt, "790", "457", "1");
  for (const name of [
    "ci-manifest.json",
    "release-manifest.json",
    "windows-desktop-qualification.json",
  ]) {
    assert.deepEqual(
      readFileSync(join(output, name)),
      readFileSync(join(second, name)),
      "release retry changed " + name,
    );
  }
  const publicReceipt = JSON.parse(
    readFileSync(join(output, "windows-desktop-qualification.json")),
  );
  assert.equal(publicReceipt.release, undefined);
  execFileSync(
    process.execPath,
    [fileURLToPath(new URL("./check-npm-promotion.mjs", import.meta.url)), output, revision, version],
    { stdio: "inherit" },
  );
  write(join(second, "ci-manifest.json"), Buffer.concat([original, Buffer.from("\n")]));
  assert.throws(() => verify(second, revision, version));
  write(join(output, "windows-desktop-qualification.json"), "altered receipt");
  assert.throws(() => verify(output, revision, version));
  const reason =
    "failed to load AGENTS.md instructions for environment `local`: failed to prepare fs sandbox: failed to prepare MXC sandbox: native MXC is unavailable on this executor";
  const serverError = {
    code: 2,
    signal: null,
    killed: false,
    stdout: "",
    stderr:
      [
        "Reading additional input from stdin. Close stdin to start the turn.",
        "2026-12-24T23:58:55.653863Z ERROR codex_core::session: Failed to create session: " +
          reason,
        "Error: thread/start: thread/start failed: error creating thread: " +
          reason +
          " (code -32603)",
      ].join("\n") + "\n",
  };
  const serverState = {
    runner: {
      product_type: 3,
      os_version: "10.0.20348",
      build_number: "20348",
      os_64bit: true,
      process_architecture: "x64",
      cpu_architectures: [9],
    },
    version: "codex-cli 0.179.0",
    provider_requests: 0,
    review_requests: 0,
    skill_selected: false,
    skill_requested: false,
    execution_requested: false,
    tool_result: false,
    report_exists: false,
    status_exists: false,
    session_exists: false,
  };
  assert.equal(verifyServerMxcRefusal(serverError, serverState).exit, 2);
  const serverMutations = [
    (e) => {
      e.code = 0;
    },
    (e) => {
      e.code = -1;
    },
    (e) => {
      e.code = "ENOENT";
    },
    (e) => {
      e.code = 0xc0000005;
    },
    (e) => {
      e.signal = "SIGTERM";
    },
    (e) => {
      e.killed = true;
    },
    (e) => {
      e.stdout = '{"type":"thread.started"}\n';
    },
    (e) => {
      e.stderr = e.stderr.replace(
        "native MXC is unavailable on this executor",
        "LOCALAPPDATA is required",
      );
    },
    (e) => {
      e.stderr += "unexpected failure\n";
    },
    (e, s) => {
      s.version = "codex-cli 0.180.0";
    },
    (e, s) => {
      s.runner.product_type = 1;
    },
    (e, s) => {
      s.runner.build_number = "26100";
    },
    (e, s) => {
      s.runner.cpu_architectures = [12];
    },
    (e, s) => {
      s.provider_requests = 1;
    },
    (e, s) => {
      s.review_requests = 1;
    },
    (e, s) => {
      s.skill_requested = true;
    },
    (e, s) => {
      s.execution_requested = true;
    },
    (e, s) => {
      s.report_exists = true;
    },
    (e, s) => {
      s.status_exists = true;
    },
    (e, s) => {
      s.session_exists = true;
    },
  ];
  for (const mutate of serverMutations) {
    const error = structuredClone(serverError),
      state = structuredClone(serverState);
    mutate(error, state);
    assert.throws(() => verifyServerMxcRefusal(error, state));
  }
  console.log(
    "six-target development assembly, deterministic two-attempt admission, exact Server refusal, unchanged CI bytes and " +
      (mutations.length + 8 + serverMutations.length) +
      " rejection cases passed",
  );
} finally {
  rmSync(root, { recursive: true, force: true });
}
