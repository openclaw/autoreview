import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { stripTypeScriptTypes } from "node:module";
import { createServer as createSocketServer } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";

const [installation, sourcePlugin, guestSkill, dockerImage] = process.argv.slice(2);
assert.ok(
  dockerImage,
  "usage: node scripts/check-gateway-review.mjs <installed OpenClaw npm root> <autoreview plugin directory> <exported native or released Python guest skill> <local Docker image>",
);
const native = existsSync(join(guestSkill, "skill.json"));
const skillInstruction = native
  ? "call the session's `autoreview` tool"
  : "bound `autoreview` tool inside an";
assert.ok(
  readFileSync(join(guestSkill, "SKILL.md"), "utf8").includes(skillInstruction),
  "guest skill must describe the caller-bound tool",
);
const cli = realpathSync(join(installation, "node_modules/openclaw/openclaw.mjs"));
const docker = (...args) =>
  execFileSync("docker", args, { encoding: "utf8", timeout: 15000 }).trim();
docker("image", "inspect", dockerImage);
const socket =
  process.env.DOCKER_HOST || docker("context", "inspect", "--format", "{{.Endpoints.docker.Host}}");
assert.ok(socket.startsWith("unix://"), "a local Docker engine is required");
const root = realpathSync(mkdtempSync(join(tmpdir(), "autoreview-gateway-")));
const workspace = join(root, "repo"),
  state = join(root, "state"),
  plugin = join(root, "plugin");
const prefix = "arq-" + randomUUID().slice(0, 12) + "-",
  session = "agent:main:qualification-" + randomUUID();
const token = randomUUID(),
  fixtureKey = "synthetic-provider";
const ownedContainers = () =>
  docker("ps", "-aq", "--filter", "name=^/" + prefix)
    .split(/\s+/)
    .filter(Boolean);
assert.deepEqual(ownedContainers(), []);
const env = {
  PATH: process.env.PATH,
  HOME: root,
  USERPROFILE: root,
  OPENCLAW_HOME: root,
  OPENCLAW_STATE_DIR: state,
  OPENCLAW_CONFIG_PATH: join(root, "openclaw.json"),
  OPENCLAW_INTERNAL_WORKER_TMPDIR: join(root, "host-scratch"),
  DOCKER_HOST: socket,
  OPENCLAW_GATEWAY_TOKEN: token,
  NO_PROXY: "127.0.0.1",
  LANG: "C.UTF-8",
};
const run = promisify(execFile);
const model = (id) => ({
  id,
  name: id,
  input: ["text"],
  contextWindow: 64000,
  maxTokens: 4096,
  reasoning: false,
});
const report = {
  findings: [
    {
      title: "Restore inclusive threshold",
      body: "An order of exactly 100 qualifies.",
      priority: "P2",
      confidence: 1,
      category: "regression",
      code_location: { file_path: "discount.js", line: 3 },
      source_attribution: null,
    },
  ],
  overall_correctness: "patch is incorrect",
  overall_explanation: "The new threshold excludes an eligible order.",
  overall_confidence: 1,
  review_completion: "complete",
};
let gateway,
  failure,
  gatewayErrors = "",
  actorTurns = 0,
  reviewerCalls = 0,
  skillReads = 0,
  phase = "allowed",
  observedResult;
const server = createServer(async (req, res) => {
  try {
    const chunks = [];
    let size = 0;
    for await (const chunk of req) {
      size += chunk.length;
      assert.ok(size < 4_000_000);
      chunks.push(chunk);
    }
    const body = JSON.parse(Buffer.concat(chunks));
    assert.equal(req.headers.authorization, "Bearer " + fixtureKey);
    const messages = body.messages;
    assert.ok(Array.isArray(messages), "expected OpenAI chat-completions transport");
    let content, call;
    if (body.model === "reviewer") {
      assert.equal(phase, "allowed", "unadmitted model reached inference");
      assert.ok(
        !(body.tools || []).length && JSON.stringify(messages).includes("return total > 100;"),
      );
      reviewerCalls++;
      content = JSON.stringify(report);
    } else {
      assert.equal(body.model, "actor");
      actorTurns++;
      const inventory = (body.tools || []).map((t) => t.function?.name);
      assert.ok(
        ["skills_read", "autoreview"].every((t) => inventory.includes(t)),
        "session tool inventory: " + inventory.join(", "),
      );
      const results = messages.filter((m) => m.role === "tool");
      const result = results.at(-1);
      if (!result) {
        // The installed reader accepts an exact known name, including when
        // the Gateway sends a compact catalog without filesystem locations.
        call = {
          id: "call_" + randomUUID(),
          type: "function",
          function: { name: "skills_read", arguments: JSON.stringify({ name: "autoreview" }) },
        };
      } else if (results.length === 1) {
        assert.ok(
          JSON.stringify(result.content).includes(skillInstruction),
          "the reader did not return the installed sandbox instructions",
        );
        skillReads++;
        call = {
          id: "call_" + randomUUID(),
          type: "function",
          function: {
            name: "autoreview",
            arguments: JSON.stringify({
              mode: "commit",
              commit: "HEAD",
              model: phase === "allowed" ? "fixture/reviewer" : "fixture/unadmitted",
              maxPriority: "P3",
              timeoutSeconds: 70,
            }),
          },
        };
      } else {
        observedResult =
          typeof result.content === "string" ? result.content : JSON.stringify(result.content);
        if (phase === "allowed") {
          assert.ok(
            observedResult.includes("discount.js") &&
              /"line"\s*:\s*3\b/.test(observedResult) &&
              observedResult.includes("findings") &&
              observedResult.includes("fixture/reviewer"),
            "bound tool failed: " + observedResult.slice(0, 600),
          );
        } else {
          assert.match(
            observedResult,
            /no permitted reviewer model|model (?:is )?not (?:allowed|permitted)|model access denied/i,
          );
          assert.ok(!observedResult.includes("Restore inclusive threshold"));
        }
        content = "Qualification complete.";
      }
    }
    const base = { id: "chatcmpl-" + randomUUID(), created: 1, model: body.model };
    const message = call
      ? { role: "assistant", tool_calls: [call] }
      : { role: "assistant", content };
    const reason = call ? "tool_calls" : "stop";
    if (!body.stream) {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          ...base,
          object: "chat.completion",
          choices: [{ index: 0, message, finish_reason: reason }],
        }),
      );
    } else {
      const delta = call ? { role: "assistant", tool_calls: [{ index: 0, ...call }] } : message;
      res.writeHead(200, { "Content-Type": "text/event-stream" });
      for (const [part, finish] of [
        [delta, null],
        [{}, reason],
      ])
        res.write(
          "data: " +
            JSON.stringify({
              ...base,
              object: "chat.completion.chunk",
              choices: [{ index: 0, delta: part, finish_reason: finish }],
            }) +
            "\n\n",
        );
      res.end("data: [DONE]\n\n");
    }
  } catch (error) {
    failure = error;
    res.writeHead(400);
    res.end("Fixture rejected request");
  }
});
async function unusedPort() {
  const listener = createSocketServer();
  await new Promise((resolve, reject) =>
    listener.on("error", reject).listen(0, "127.0.0.1", resolve),
  );
  const port = listener.address().port;
  await new Promise((done) => listener.close(done));
  return port;
}
try {
  mkdirSync(workspace);
  mkdirSync(env.OPENCLAW_INTERNAL_WORKER_TMPDIR, { mode: 0o700 });
  const git = (...args) =>
    execFileSync(
      "git",
      [
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgSign=false",
        ...args,
      ],
      { cwd: workspace, env, stdio: "pipe" },
    );
  git("init", "--template=", "-b", "main");
  const path = join(workspace, "discount.js");
  writeFileSync(
    path,
    "function discount(total) {\n  // inclusive threshold\n  return total >= 100;\n}\n",
  );
  git("add", "discount.js");
  git("commit", "-qm", "base");
  writeFileSync(path, readFileSync(path, "utf8").replace(">= 100", "> 100"));
  git("commit", "-qam", "regression");
  const installed = join(state, "skills", "autoreview");
  mkdirSync(join(state, "skills"), { recursive: true });
  cpSync(realpathSync(guestSkill), installed, { recursive: true, dereference: true });
  mkdirSync(join(plugin, "src"), { recursive: true });
  symlinkSync(realpathSync(join(installation, "node_modules")), join(root, "node_modules"));
  cpSync(join(sourcePlugin, "openclaw.plugin.json"), join(plugin, "openclaw.plugin.json"));
  const pkg = JSON.parse(readFileSync(join(sourcePlugin, "package.json")));
  pkg.openclaw.extensions = ["./index.js"];
  writeFileSync(join(plugin, "package.json"), JSON.stringify(pkg));
  for (const file of ["index", "src/tool"])
    writeFileSync(
      join(plugin, file + ".js"),
      stripTypeScriptTypes(readFileSync(join(sourcePlugin, file + ".ts"), "utf8")),
    );
  await new Promise((done, reject) => server.on("error", reject).listen(0, "127.0.0.1", done));
  const port = await unusedPort();
  const cfg = {
    update: { checkOnStart: false },
    agents: {
      defaults: {
        workspace,
        skipBootstrap: true,
        model: { primary: "fixture/actor" },
        models: Object.fromEntries(
          ["fixture/actor", "fixture/reviewer"].map((id) => [
            id,
            { agentRuntime: { id: "openclaw" } },
          ]),
        ),
        sandbox: {
          mode: "all",
          scope: "session",
          workspaceAccess: "rw",
          docker: {
            image: dockerImage,
            containerPrefix: prefix,
            network: "none",
            readOnlyRoot: true,
            capDrop: ["ALL"],
          },
        },
      },
    },
    models: {
      providers: {
        fixture: {
          baseUrl: "http://127.0.0.1:" + server.address().port + "/v1",
          api: "openai-completions",
          apiKey: fixtureKey,
          request: { allowPrivateNetwork: true },
          models: ["actor", "reviewer"].map(model),
        },
      },
    },
    plugins: {
      allow: ["autoreview"],
      load: { paths: [plugin] },
      entries: { autoreview: { enabled: true } },
      slots: { memory: "none" },
    },
    tools: {
      allow: ["skills_read", "autoreview"],
      sandbox: { tools: { allow: ["skills_read", "autoreview"] } },
      codeMode: false,
      toolSearch: false,
    },
    gateway: { mode: "local", port, bind: "loopback", auth: { mode: "token", token } },
  };
  writeFileSync(env.OPENCLAW_CONFIG_PATH, JSON.stringify(cfg), { mode: 0o600 });
  gateway = spawn(
    process.execPath,
    [cli, "gateway", "--port", String(port), "--bind", "loopback"],
    { env, cwd: root, stdio: ["ignore", "pipe", "pipe"] },
  );
  for (const stream of [gateway.stdout, gateway.stderr])
    stream.on("data", (b) => {
      gatewayErrors = (gatewayErrors + b).slice(-5000);
    });
  const rpc = async (method, params = {}, timeout = 15000) => {
    const { stdout } = await run(
      process.execPath,
      [
        cli,
        "gateway",
        "call",
        method,
        "--json",
        "--params",
        JSON.stringify(params),
        "--timeout",
        String(timeout),
      ],
      { env, cwd: root, timeout: timeout + 20000, maxBuffer: 2_000_000 },
    );
    return JSON.parse(stdout);
  };
  let online = false;
  for (let i = 0; i < 100 && gateway.exitCode === null; i++) {
    try {
      const res = await fetch("http://127.0.0.1:" + port + "/healthz", {
        signal: AbortSignal.timeout(1000),
      });
      if (res.ok) {
        online = true;
        break;
      }
    } catch {}
    await delay(300);
  }
  assert.ok(online, "isolated Gateway did not become ready");
  assert.equal((await rpc("system.info")).pid, gateway.pid);
  const caller = await rpc("users.self");
  assert.ok(caller.profile?.id, "Gateway did not bind a caller identity");
  for (phase of ["allowed", "denied"]) {
    observedResult = undefined;
    const id = randomUUID();
    const requested = phase === "allowed" ? "fixture/reviewer" : "fixture/unadmitted";
    await rpc("chat.send", {
      sessionKey: session + "-" + phase,
      message:
        "Read the installed Auto Review skill and use it to review HEAD with " + requested + ".",
      idempotencyKey: id,
    });
    const terminal = await rpc("agent.wait", { runId: id, timeoutMs: 100000 }, 105000);
    if (failure) throw failure;
    assert.equal(
      terminal.status,
      "ok",
      JSON.stringify({ terminal: terminal.status, phase, actorTurns, skillReads, reviewerCalls }),
    );
    assert.ok(observedResult, "no session-bound tool result reached the caller");
    assert.equal(reviewerCalls, 1);
  }
  assert.equal(skillReads, 2);
  console.log(
    JSON.stringify({
      gateway_session: true,
      guest: native ? "native" : "python",
      caller_bound: true,
      installed_skill_reads: skillReads,
      actor_turns: actorTurns,
      reviewer_requests: reviewerCalls,
      denied_requests: 0,
      finding: "discount.js:3",
    }),
  );
} catch (error) {
  const safe = (s) =>
    String(s)
      .replaceAll(token, "<fixture-token>")
      .replaceAll(root, "<fixture-home>")
      .replaceAll(resolve(installation), "<fixture-install>");
  throw new Error(
    safe(failure?.message || error.message) +
      "\n" +
      safe((error.stderr || "").slice(-700)) +
      "\n" +
      safe(gatewayErrors.slice(-1600)),
  );
} finally {
  if (gateway && gateway.exitCode === null && gateway.signalCode === null) {
    const ended = once(gateway, "exit");
    gateway.kill("SIGTERM");
    const deadline = setTimeout(() => gateway.kill("SIGKILL"), 8000);
    await ended.finally(() => clearTimeout(deadline));
  }
  if (server.listening) {
    server.closeAllConnections();
    await new Promise((done) => server.close(done));
  }
  // Docker's session scope key can differ from the chat key. Verify both the
  // random name and the private bind root before removing an exact container.
  for (const id of ownedContainers()) {
    const [container] = JSON.parse(docker("inspect", id));
    assert.ok(container.Name.startsWith("/" + prefix));
    assert.ok(
      container.Mounts.some(
        (mount) => mount.Type === "bind" && mount.Source.startsWith(root + "/"),
      ),
    );
    docker("rm", "-f", id);
  }
  rmSync(root, { recursive: true, force: true });
}
