import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import { parseArgs, promisify } from "node:util";
import { setTimeout as delay } from "node:timers/promises";
import { randomUUID } from "node:crypto";
import { createServer } from "node:http";
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const { positionals, values } = parseArgs({
  allowPositionals: true,
  options: {
    phase: { type: "string" },
    "previous-native": { type: "string" },
  },
});
const [install, source, guest, wrong, legacy, image] = positionals.map((p, i) =>
  i === 5 ? p : resolve(p),
);
const phase = values.phase;
assert.ok(
  positionals.length === 6,
  "usage: node scripts/check-plugin-guest.mjs <npm-install> <OpenClaw tool.ts> <Linux skill> <incompatible skill> <released Python skill> <matching local Debian SCM image> [--previous-native <pre-protocol Linux skill>] [--phase native|legacy|lifecycle]",
);
const { build } = JSON.parse(readFileSync(join(guest, "skill.json"), "utf8"));
assert.equal(build.os, "linux");
const dockerArch = { x86_64: "amd64", aarch64: "arm64" }[build.arch];
assert.ok(dockerArch, "unsupported guest architecture");
assert.ok(
  !phase || ["native", "legacy", "lifecycle"].includes(phase),
  "unknown guest qualification phase",
);
let stalled = false,
  closedStall = false;
const root = realpathSync(mkdtempSync(join(tmpdir(), "autoreview-plugin-e2e-")));
const dockerEnv = { PATH: process.env.PATH, HOME: process.env.HOME };
if (process.env.DOCKER_HOST) dockerEnv.DOCKER_HOST = process.env.DOCKER_HOST;
const docker = (args, opts = {}) =>
  execFileSync("docker", args, { env: dockerEnv, encoding: "utf8", timeout: 30000, ...opts });
const run = promisify(execFile);
const name = "autoreview-guest-" + randomUUID();
let created = false,
  calls = 0,
  providerFailure;
const report = {
  findings: [
    {
      title: "Restore the inclusive threshold",
      body: "Orders at 100 qualify.",
      priority: "P2",
      confidence: 1,
      category: "regression",
      code_location: { file_path: "discount.js", line: 3 },
      source_attribution: null,
    },
  ],
  overall_correctness: "patch is incorrect",
  overall_explanation: "The threshold became exclusive.",
  overall_confidence: 1,
  review_completion: "complete",
};
const server = createServer(async (req, res) => {
  try {
    const chunks = [];
    for await (const part of req) chunks.push(part);
    const body = JSON.parse(Buffer.concat(chunks));
    assert.equal(req.headers.authorization, "Bearer fixture");
    assert.equal(body.model, "reviewer");
    assert.ok(!(body.tools || []).length);
    assert.ok(JSON.stringify(body.messages).includes("return total > 100;"));
    calls++;
    if (stalled) {
      res.on("close", () => {
        closedStall = true;
      });
      return;
    }
    const message = { role: "assistant", content: JSON.stringify(report) },
      base = { id: "chatcmpl-fixture", created: 1, model: body.model };
    if (!body.stream) {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          ...base,
          object: "chat.completion",
          choices: [{ index: 0, message, finish_reason: "stop" }],
        }),
      );
      return;
    }
    res.writeHead(200, { "Content-Type": "text/event-stream" });
    for (const [delta, finish_reason] of [
      [message, null],
      [{}, "stop"],
    ])
      res.write(
        "data: " +
          JSON.stringify({
            ...base,
            object: "chat.completion.chunk",
            choices: [{ index: 0, delta, finish_reason }],
          }) +
          "\n\n",
      );
    res.end("data: [DONE]\n\n");
  } catch (err) {
    providerFailure = err;
    res.writeHead(400);
    res.end("Fixture rejected request");
  }
});
try {
  // The host CLI reads only this synthetic provider config and state. Docker
  // uses the operator's existing client context solely to start the test guest.
  for (const k of Object.keys(process.env))
    if (!["PATH", "LANG", "LC_ALL", "TMPDIR", "SystemRoot"].includes(k)) delete process.env[k];
  const home = join(root, "home");
  mkdirSync(home, { mode: 0o700 });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const model = {
    id: "reviewer",
    name: "Fixture reviewer",
    contextWindow: 64000,
    maxTokens: 4096,
    input: ["text"],
    reasoning: false,
  };
  const config = {
    models: {
      providers: {
        fixture: {
          baseUrl: "http://127.0.0.1:" + server.address().port + "/v1",
          api: "openai-completions",
          apiKey: "fixture",
          request: { allowPrivateNetwork: true },
          models: [model],
        },
      },
    },
    agents: { defaults: { model: { primary: "fixture/reviewer" } } },
  };
  writeFileSync(join(home, "openclaw.json"), JSON.stringify(config));
  Object.assign(process.env, {
    HOME: home,
    USERPROFILE: home,
    NO_PROXY: "127.0.0.1",
    OPENCLAW_HOME: home,
    OPENCLAW_STATE_DIR: join(home, "state"),
    OPENCLAW_CONFIG_PATH: join(home, "openclaw.json"),
  });
  symlinkSync(join(install, "node_modules"), join(root, "node_modules"));
  copyFileSync(source, join(root, "plugin.mts"));
  const { createAutoReviewTool } = await import(pathToFileURL(join(root, "plugin.mts")).href);
  const gitBin = join(root, "bin");
  mkdirSync(gitBin);
  symlinkSync("/usr/bin/git", join(gitBin, "git"));
  // The legacy helper contract needs Python and Git. Exercise an image
  // without an executable /bin/dd for both the released and upgraded plugin.
  const unavailableDd = join(root, "unavailable-dd");
  writeFileSync(unavailableDd, "", { mode: 0o444 });
  const mounts = [
    [unavailableDd, "/bin/dd"],
    [guest, "/skills/native"],
    [wrong, "/skills/wrong"],
    [legacy, "/skills/legacy"],
    [gitBin, "/bin-review"],
  ];
  if (values["previous-native"])
    mounts.push([resolve(values["previous-native"]), "/skills/previous"]);
  docker([
    "create",
    "--pull=never",
    "--platform=linux/" + dockerArch,
    "--name",
    name,
    "--label",
    "org.openclaw.autoreview.fixture=" + name,
    "--network=none",
    "--read-only",
    "--tmpfs",
    "/tmp:rw,nosuid,nodev",
    "--tmpfs",
    "/review:rw,nosuid,nodev,mode=1777",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--user",
    "65534:65534",
    "--workdir",
    "/review",
    ...mounts.flatMap(([src, dst]) => [
      "--mount",
      "type=bind,src=" + src + ",dst=" + dst + ",readonly",
    ]),
    image,
    "/bin/sleep",
    "infinity",
  ]);
  created = true;
  docker(["start", name]);
  docker(["exec", name, "/bin/sh", "-eu", "-c", "test ! -x /bin/dd"]);
  docker([
    "exec",
    "-i",
    name,
    "/bin/sh",
    "-eu",
    "-c",
    'mkdir /review/source; cd /review/source; git init -q; git config user.name Fixture; git config user.email fixture@example.invalid; printf "function discount(total) {\\n  // inclusive threshold\\n  return total >= 100;\\n}\\n" > discount.js; git add .; git commit -qm base; sed -i "s/>= 100/> 100/" discount.js; git add .; git commit -qm regression',
  ]);
  const cleanupModule = resolve(dirname(source), "../../../src/agents/sandbox/process-cleanup.ts");
  const { createSandboxProcessCleanup } = await import(pathToFileURL(cleanupModule).href);
  const execGuest = async (args, opts = {}) => {
    const cleanup = createSandboxProcessCleanup(async ({ script, args, signal }) => {
      await run("docker", ["exec", name, "/bin/sh", "-c", script, "sh", ...args], {
        env: dockerEnv,
        signal,
        timeout: 6500,
      });
      return { code: 0, stdout: "", stderr: "" };
    }, {});
    const cmd = [
      "exec",
      "-i",
      ...Object.entries(cleanup.env).flatMap(([k, v]) => ["--env", k + "=" + v]),
      "--workdir",
      "/review/source",
      "--env",
      "HOME=/tmp",
      "--env",
      "TMPDIR=/review/source",
      "--env",
      "PATH=" + (opts.legacy ? "/usr/bin:/bin" : "/bin-review"),
      name,
      ...args,
    ];
    const result = run("docker", cmd, {
      env: dockerEnv,
      encoding: "utf8",
      maxBuffer: opts.maxOutputBytes ?? 8 * 1024 * 1024,
      signal: opts.signal,
      timeout: 120000,
    });
    result.child.stdin.on("error", () => {});
    result.child.stdin.end(opts.input ?? "");
    try {
      const { stdout, stderr } = await result;
      return { code: 0, stdout, stderr };
    } catch (e) {
      if (opts.signal?.aborted) {
        await cleanup.terminate();
        throw opts.signal.reason;
      }
      if (typeof e.code === "number") return { code: e.code, stdout: e.stdout, stderr: e.stderr };
      throw e;
    }
  };
  let selected = "native",
    admissions = 0,
    admit = true,
    revoke = false,
    checks = 0;
  const controller = new AbortController();
  const context = {
    runtimeConfig: config,
    assertInvocationCurrent() {},
    assertCompleteResult(data) {
      assert.ok(Buffer.byteLength(data) < 8 * 1024 * 1024);
    },
    sandbox: {
      installedSkillRoots: { autoreview: "/skills/native" },
      run(options) {
        return execGuest(options.argv, { ...options, legacy: selected === "legacy" });
      },
    },
    modelExecution: {
      cliEntryPath: join(install, "node_modules/openclaw/openclaw.mjs"),
      async run(sel, action, signal) {
        admissions++;
        if (!admit) throw Error("caller denied fixture model");
        assert.equal(sel.model, "fixture/reviewer");
        // Keep model admission deterministic. The installed SDK still launches
        // the real CLI, performs the last admission before stdin and decodes it.
        return action({
          agentId: "main",
          model: sel.model,
          signal: signal ?? controller.signal,
          assertCurrent() {
            if (revoke && new Error().stack.includes("beforeInput")) {
              checks++;
              throw Error("caller revoked fixture model");
            }
          },
        });
      },
    },
  };
  let createTool = createAutoReviewTool;
  const execute = (budget = 90) =>
    createTool(context).execute("review", {
      mode: "commit",
      commit: "HEAD",
      maxPriority: "P2",
      model: "fixture/reviewer",
      timeoutSeconds: budget,
    });
  assert.equal((await execGuest(["/bin/uname", "-m"])).stdout.trim(), build.arch);
  assert.notEqual(
    (await execGuest(["/bin/sh", "-c", "command -v python || command -v python3"])).code,
    0,
  );
  const select = (kind) => {
    selected = kind;
    context.sandbox.installedSkillRoots.autoreview = "/skills/" + kind;
  };
  if (values["previous-native"]) {
    select("previous");
    const valid = await execGuest([
      "/skills/previous/scripts/autoreview",
      "skill",
      "verify",
      "--dir",
      "/skills/previous",
    ]);
    assert.equal(valid.code, 0, valid.stderr);
    await assert.rejects(execute(), /verify its installed guest helper/);
    assert.equal(admissions, 0);
    assert.equal(calls, 0);
  }
  if (phase !== "legacy" && phase !== "lifecycle") {
    select("wrong");
    await assert.rejects(execute, /verify its installed guest helper/);
    assert.equal(admissions, 0);
    assert.equal(calls, 0);
    select("native");
    admit = false;
    await assert.rejects(execute, /caller denied/);
    assert.equal(calls, 0);
    admit = true;
    revoke = true;
    await assert.rejects(execute, /caller revoked/);
    assert.equal(calls, 0);
    assert.equal(checks, 1, "the SDK must check revocation at its actual beforeInput callback");
    revoke = false;
  }
  let publishedCalls = 0;
  async function verifyFinding(kind) {
    select(kind);
    const result = await execute();
    assert.equal(result.details.report.findings[0].code_location.line, 3);
    assert.equal(result.details.status.status, "findings");
    assert.deepEqual(result.details.status.effective_models, ["fixture/reviewer"]);
    console.log(kind + " guest returned the scoped finding at discount.js:3");
  }
  if (!phase) {
    const released = join(install, "node_modules/openclaw/dist/extensions/autoreview/api.js");
    createTool = (await import(pathToFileURL(released).href)).createAutoReviewTool;
    await verifyFinding("legacy");
    publishedCalls++;
    const admittedBeforeSwitch = admissions;
    select("native");
    await assert.rejects(execute(), (error) => error instanceof Error && error.message.length > 0);
    assert.equal(
      admissions,
      admittedBeforeSwitch,
      "the released plugin must visibly refuse a native-only skill before admission",
    );
    assert.equal(calls, publishedCalls);
    createTool = createAutoReviewTool;
  }
  const kinds =
    phase === "lifecycle"
      ? []
      : phase === "legacy"
        ? ["legacy"]
        : phase === "native"
          ? ["native"]
          : ["legacy", "native", "legacy"];
  for (const kind of kinds) await verifyFinding(kind);
  if (providerFailure) throw providerFailure;
  assert.equal(calls, kinds.length + publishedCalls);
  const denials = phase === "legacy" || phase === "lifecycle" ? 0 : 2;
  assert.equal(admissions, kinds.length + publishedCalls + denials);
  if (!phase || phase === "lifecycle") {
    select("native");
    const before = calls;
    stalled = true;
    await assert.rejects(execute(30), /timeoutSeconds budget/);
    assert.equal(
      calls,
      before + 1,
      "timeout must occur after the real provider received the input",
    );
  }
  const end = Date.now() + 12_000;
  for (;;) {
    const clean = await execGuest([
      "/bin/sh",
      "-c",
      'for entry in /tmp/openclaw-autoreview-*; do [ ! -e "$entry" ] || exit 1; done; ! /bin/ps -C autoreview -o pid= | /bin/grep -q "[0-9]"',
    ]);
    if (clean.code === 0 && (!stalled || closedStall)) break;
    assert.ok(
      Date.now() < end,
      "the guest operation, helper or reviewer connection survived cleanup",
    );
    await delay(150);
  }
  console.log(
    "Cross-platform plugin qualification passed with a read-only linux/" + dockerArch + " guest and restricted host CLI",
  );
} finally {
  server.closeAllConnections();
  server.close();
  try {
    if (created) {
      docker(["rm", "--force", name]);
    } else {
      // A timed-out client may still have created the container on the daemon.
      const id = docker(["ps", "-aq", "--filter", "label=org.openclaw.autoreview.fixture=" + name]).trim();
      if (id) docker(["rm", "--force", id]);
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}
