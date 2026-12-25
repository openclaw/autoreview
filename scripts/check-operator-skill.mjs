import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { delimiter, dirname, join, relative } from "node:path";
import { promisify } from "node:util";
import { zstdDecompressSync } from "node:zlib";
import { verifyServerMxcRefusal } from "./release/manifest.mjs";
import { finishFixture, operatorShellChunk, removeFixture, selectedCodexSkill } from "./fixtures/qualification.mjs";

const [candidatePath, codexPath, claudePath, gitPath, only] = process.argv.slice(2);
assert.ok(
  candidatePath && codexPath && claudePath && gitPath,
  "usage: node scripts/check-operator-skill.mjs <native> <codex> <claude> <git> [codex|claude|server-2022-mxc-unavailable]",
);
const expectServerRefusal = only === "server-2022-mxc-unavailable";
assert.ok(!only || ["codex", "claude"].includes(only) || expectServerRefusal);
if (expectServerRefusal) assert.deepEqual([process.platform, process.arch], ["win32", "x64"]);
const [candidate, codex, claude] = [candidatePath, codexPath, claudePath].map((p) =>
  realpathSync.native(p),
);
// Apple's dispatcher launches xcodebuild to locate Git. Admit the selected tool
// itself so the operator sandbox doesn't need access to the surrounding IDE.
const selectedGit = realpathSync.native(gitPath);
const git =
  process.platform === "darwin" && selectedGit === "/usr/bin/git"
    ? realpathSync(execFileSync("/usr/bin/xcrun", ["--find", "git"], { encoding: "utf8" }).trim())
    : selectedGit;

const run = promisify(execFile);
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const nativeDigest = digest(readFileSync(candidate));
const finding = {
  title: "Include the boundary order",
  body: "An order of exactly 100 loses its discount.",
  priority: "P2",
  confidence: 1,
  category: "regression",
  code_location: { file_path: "discount.js", line: 3 },
  source_attribution: null,
};
const review = {
  findings: [finding],
  review_completion: "complete",
  overall_correctness: "patch is incorrect",
  overall_explanation: "The changed threshold excludes eligible orders.",
  overall_confidence: 1,
};
const words = (value) =>
  typeof value === "string"
    ? [value]
    : value && typeof value === "object"
      ? Object.values(value).flatMap(words)
      : [];
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

function claudeReply(res, request, block) {
  const tool = block.type === "tool_use";
  const message = {
    id: "msg_" + randomUUID(),
    type: "message",
    role: "assistant",
    model: request.model,
    content: [block],
    stop_reason: tool ? "tool_use" : "end_turn",
    stop_sequence: null,
    usage: { input_tokens: 20, output_tokens: 10 },
  };
  if (!request.stream) {
    res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(message));
    return;
  }
  res.writeHead(200, { "content-type": "text/event-stream" });
  const event = (type, fields) =>
    res.write("event: " + type + "\ndata: " + JSON.stringify({ type, ...fields }) + "\n\n");
  event("message_start", { message: { ...message, content: [], stop_reason: null } });
  event("content_block_start", {
    index: 0,
    content_block: tool ? { ...block, input: {} } : { ...block, text: "" },
  });
  event("content_block_delta", {
    index: 0,
    delta: tool
      ? { type: "input_json_delta", partial_json: JSON.stringify(block.input) }
      : { type: "text_delta", text: block.text },
  });
  event("content_block_stop", { index: 0 });
  event("message_delta", {
    delta: { stop_reason: message.stop_reason, stop_sequence: null },
    usage: { output_tokens: 10 },
  });
  event("message_stop", {});
  res.end();
}

function codexReply(res, item) {
  res.writeHead(200, { "content-type": "text/event-stream" });
  const response = { id: "resp_" + randomUUID() };
  for (const event of [
    { type: "response.created", response },
    { type: "response.output_item.done", item },
    {
      type: "response.completed",
      response: {
        ...response,
        status: "completed",
        output: [item],
        usage: { input_tokens: 20, output_tokens: 10, total_tokens: 30 },
      },
    },
  ]) {
    res.write("event: " + event.type + "\ndata: " + JSON.stringify(event) + "\n\n");
  }
  res.end();
}

async function qualify(host) {
  const root = realpathSync.native(mkdtempSync(join(realpathSync.native(tmpdir()), "autoreview-operator-")));
  let operatorError;
  const shellProgress = { tail: "", found: false, chunks: 0 };
  let expectedCall = "call_review", shellSession = null;
  const home = join(root, "home"),
    temp = join(root, "tmp"),
    repo = join(root, "repo");
  const config = join(home, host === "codex" ? ".codex" : ".claude");
  // On Windows Codex gets the user skills root from the OS known folder.
  // Its config-layer skills root keeps this isolated installation in CODEX_HOME.
  const skillHome = host === "codex" && process.platform !== "win32" ? join(home, ".agents") : config;
  const install = join(skillHome, "skills", "autoreview");
  const json = join(root, "report.json"),
    status = join(root, "status.json");
  const env = {
    HOME: home,
    USERPROFILE: home,
    TMPDIR: temp,
    TMP: temp,
    TEMP: temp,
    PATH: [
      ...new Set([
        dirname(git),
        dirname(claude),
        dirname(codex),
        ...(process.platform === "win32"
          ? [
              join(process.env.SystemRoot, "System32"),
              join(process.env.SystemRoot, "System32", "WindowsPowerShell", "v1.0"),
            ]
          : ["/usr/bin", "/bin"]),
      ]),
    ].join(delimiter),
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: join(home, ".gitconfig"),
    AUTOREVIEW_GIT: git,
    CLAUDE_CONFIG_DIR: join(home, ".claude"),
    CODEX_HOME: join(home, ".codex"),
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
    CLAUDE_CODE_DISABLE_AUTO_MEMORY: "1",
    ANTHROPIC_API_KEY: "fixture",
    CODEX_API_KEY: "fixture",
  };
  if (process.platform === "win32") {
    Object.assign(env, { SystemRoot: process.env.SystemRoot, ComSpec: process.env.ComSpec });
    if (host === "codex") {
      // MXC reads both values from its own launcher before constructing the
      // private child environment. The operator home and filesystem grants stay scoped.
      for (const name of ["SystemDrive", "LOCALAPPDATA"]) {
        assert.ok(process.env[name], "MXC needs the host's " + name);
        env[name] = process.env[name];
      }
    }
  } else env.SHELL = "/bin/sh";
  const exec = (bin, args, cwd = root) =>
    execFileSync(bin, args, { cwd, env, timeout: 30000, encoding: "utf8" });
  let selected = false,
    skillRequested = false,
    executionRequested = false,
    seenToolOutput = false,
    providerRequests = 0,
    reviews = 0,
    failure,
    server;
  try {
    for (const p of [home, temp, repo, config, env.CLAUDE_CONFIG_DIR, dirname(install)]) {
      mkdirSync(p, { recursive: true, mode: 0o700 });
    }
    writeFileSync(env.GIT_CONFIG_GLOBAL, "", { mode: 0o600, flag: "wx" });
    const version = exec(host === "codex" ? codex : claude, ["--version"]).trim();
    if (expectServerRefusal && host === "codex") assert.equal(version, "codex-cli 0.179.0");
    exec(candidate, ["skill", "export", "--dir", install]);
    const receipt = JSON.parse(exec(candidate, ["skill", "verify", "--dir", install]));
    const helper = join(install, receipt.entrypoint);
    const skill = readFileSync(join(install, "SKILL.md"), "utf8");
    assert.equal(digest(readFileSync(helper)), nativeDigest);
    const body = skill.replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n/, "").trim();
    const checkedGit = (...args) =>
      exec(
        git,
        [
          "-c",
          "user.name=Fixture",
          "-c",
          "user.email=fixture@example.invalid",
          "-c",
          "commit.gpgSign=false",
          "-c",
          "core.autocrlf=false",
          ...args,
        ],
        repo,
      );
    checkedGit("init", "-q", "--template=", "-b", "main");
    const source =
      "function discount(total) {\n  // Include exactly 100.\n  return total >= 100;\n}\n";
    writeFileSync(join(repo, "discount.js"), source);
    checkedGit("add", "--", "discount.js");
    checkedGit("commit", "-qm", "base");
    writeFileSync(join(repo, "discount.js"), source.replace(">= 100", "> 100"));
    checkedGit("commit", "-qam", "changed threshold");
    const argv = [
      helper,
      "--mode",
      "commit",
      "--commit",
      "HEAD",
      "--engine",
      "claude",
      "--claude-bin",
      claude,
      "--model",
      "claude-sonnet-4-6",
      "--no-tools",
      "--no-web-search",
      "--max-priority",
      "P2",
      "--expect-findings",
      "--json-output",
      json,
      "--status-output",
      status,
      "--engine-timeout-seconds",
      "45",
    ];
    const command =
      process.platform === "win32" && host === "codex"
        ? "& " + argv.map((value) => "'" + value.replaceAll("'", "''") + "'").join(" ")
        : argv
            .map((value) =>
              quote(process.platform === "win32" ? value.replaceAll("\\", "/") : value),
            )
            .join(" ");
    const finish = "Operator skill review complete.";
    server = createServer(async (req, res) => {
      providerRequests++;
      try {
        const endpoint = new URL(req.url, "http://localhost").pathname;
        if (endpoint.endsWith("/count_tokens")) {
          res.writeHead(200, { "content-type": "application/json" }).end('{"input_tokens":100}');
          return;
        }
        if (req.method !== "POST" || !["/v1/responses", "/v1/messages"].includes(endpoint)) {
          res.writeHead(404).end();
          return;
        }
        const chunks = [];
        let size = 0;
        for await (const chunk of req) {
          size += chunk.length;
          assert.ok(size < 4_000_000);
          chunks.push(chunk);
        }
        const bytes = Buffer.concat(chunks);
        const request = JSON.parse(
          req.headers["content-encoding"] === "zstd"
            ? zstdDecompressSync(bytes, { maxOutputLength: 4_000_000 })
            : bytes,
        );
        const content = words(request.input ?? request.messages);
        const schema = request.tools?.find((t) => t.name === "StructuredOutput");
        if (endpoint === "/v1/messages" && schema) {
          assert.ok(executionRequested, "reviewer started before the host selected the skill");
          assert.ok(
            content.some(
              (v) => v.includes("-  return total >= 100;") && v.includes("+  return total > 100;"),
            ),
            "nested reviewer did not receive the frozen Git hunk",
          );
          assert.deepEqual(
            request.tools.map((t) => t.name),
            ["StructuredOutput"],
          );
          const hasResult = request.messages.some(
            (m) => Array.isArray(m.content) && m.content.some((b) => b.type === "tool_result"),
          );
          if (!hasResult) reviews++;
          claudeReply(
            res,
            request,
            hasResult
              ? { type: "text", text: JSON.stringify(review) }
              : { type: "tool_use", name: "StructuredOutput", id: "toolu_review", input: review },
          );
          return;
        }
        if (!executionRequested) {
          const selectedText = host === "codex"
            ? selectedCodexSkill(content, body, join(install, "SKILL.md"))
            : content.find((t) => t.includes(body));
          if (!selectedText && host === "claude" && !skillRequested) {
            assert.ok(
              request.tools.some((t) => t.name === "Skill"),
              "missing Claude Skill tool: " + request.tools.map((t) => t.name),
            );
            skillRequested = true;
            claudeReply(res, request, {
              type: "tool_use",
              name: "Skill",
              id: "toolu_skill",
              input: { skill: "autoreview" },
            });
            return;
          }
          assert.ok(selectedText, host + " did not inject the complete installed skill body");
          if (host === "claude") {
            const normalizedInstall = install.replaceAll("\\", "/");
            assert.ok(
              selectedText.replaceAll("\\", "/").includes(normalizedInstall),
              host + " did not bind the selected skill body to the exported installation",
            );
          }
          selected = true;
          assert.ok(
            request.tools.some((t) => t.name === (host === "codex" ? "exec_command" : "Bash")),
            "shell tool unavailable",
          );
          executionRequested = true;
          if (host === "codex") {
            codexReply(res, {
              type: "function_call",
              name: "exec_command",
              call_id: "call_review",
              arguments: JSON.stringify({
                cmd: command,
                workdir: repo,
                login: false,
                yield_time_ms: 1000,
                max_output_tokens: 2000,
              }),
            });
          } else {
            claudeReply(res, request, {
              type: "tool_use",
              name: "Bash",
              id: "toolu_actor",
              input: { command, timeout: 90000 },
            });
          }
          return;
        }
        if (host === "codex") {
          const state = operatorShellChunk(request.input, expectedCall, shellProgress);
          if (state.session !== null) {
            shellSession ??= state.session;
            assert.equal(state.session, shellSession, "Codex changed the active shell session");
            expectedCall = "poll_" + randomUUID();
            codexReply(res, {
              type: "function_call",
              name: "write_stdin",
              call_id: expectedCall,
              arguments: JSON.stringify({
                session_id: shellSession,
                chars: "",
                yield_time_ms: 1000,
                max_output_tokens: 2000,
              }),
            });
            return;
          }
          const facts = JSON.stringify({
            chunks: shellProgress.chunks, terminalBytes: state.bytes, reviews,
            report: existsSync(json), status: existsSync(status),
          });
          assert.equal(state.exit, 0, "Codex shell exit: " + facts);
          assert.ok(shellProgress.found, "Codex shell output omitted the finding: " + facts);
          seenToolOutput = true;
          codexReply(res, {
            type: "message",
            role: "assistant",
            id: "msg_final",
            content: [{ type: "output_text", text: finish }],
          });
        } else {
          const result = request.messages
            .flatMap((m) => (Array.isArray(m.content) ? m.content : []))
            .find((b) => b.type === "tool_result" && b.tool_use_id === "toolu_actor");
          assert.ok(
            result &&
              !result.is_error &&
              words(result.content).some((s) => s.includes("discount.js")),
            "Claude shell output: " + words(result?.content).join(" ").slice(-700),
          );
          seenToolOutput = true;
          claudeReply(res, request, { type: "text", text: finish });
        }
      } catch (err) {
        failure ??= err;
        res.writeHead(400).end();
      }
    });
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    const url = "http://127.0.0.1:" + server.address().port;
    Object.assign(env, { ANTHROPIC_BASE_URL: url, OPENAI_BASE_URL: url + "/v1" });
    const prompt =
      (host === "codex" ? "$autoreview" : "/autoreview") +
      " Review HEAD with Claude and the named operator fixture. Report the scoped finding.";
    const args =
      host === "claude"
        ? [
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--strict-mcp-config",
            "--setting-sources",
            "user",
            "--no-session-persistence",
            "--model",
            "claude-sonnet-4-6",
            "--tools",
            "Skill,Bash",
            "--allowedTools",
            "Skill(autoreview)",
            "Bash(" + command + ")",
            "--",
            prompt,
          ]
        : ["exec", "--ephemeral", "--json", "--model", "gpt-5.4", "--", prompt];
    if (host === "codex") {
      writeFileSync(
        join(config, "config.toml"),
        [
          'web_search = "disabled"',
          // The exported skill is installed locally. A marketplace sync can outlive the operator.
          "features.plugins = false",
          'model_provider = "fixture"',
          'approval_policy = "never"',
          'default_permissions = "fixture"',
          // The legacy Windows backends require root read access. MXC can bind
          // this same restricted profile and refuses launch when PSEC is unavailable.
          ...(process.platform === "win32" ? ['windows.sandbox = "mxc"'] : []),
          "[model_providers.fixture]",
          'name = "Loopback"',
          'wire_api = "responses"',
          "base_url = " + JSON.stringify(url + "/v1"),
          'env_key = "CODEX_API_KEY"',
          "supports_websockets = false",
          "request_max_retries = 0",
          "stream_max_retries = 0",
          "[permissions.fixture.filesystem]",
          '":minimal" = "read"',
          JSON.stringify(root) + ' = "write"',
          ...[...new Set([codex, claude, git])].map(
            (binary) => JSON.stringify(binary) + ' = "read"',
          ),
          "[permissions.fixture.network]",
          "enabled = true",
          "allow_local_binding = true",
          "[permissions.fixture.network.domains]",
          '"127.0.0.1" = "allow"',
          "[shell_environment_policy]",
          'inherit = "all"',
          "ignore_default_excludes = true",
        ].join("\n") + "\n",
      );
    }
    let output;
    try {
      const launched = run(host === "codex" ? codex : claude, args, {
        cwd: repo,
        env,
        timeout: 100000,
        maxBuffer: 4_000_000,
      });
      launched.child.stdin.end();
      output = await launched;
    } catch (err) {
      if (failure) throw failure;
      if (expectServerRefusal && host === "codex") {
        const runner = JSON.parse(execFileSync(join(process.env.SystemRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe"), [
          "-NoProfile", "-NonInteractive", "-Command",
          "$ErrorActionPreference='Stop'; $o=Get-CimInstance Win32_OperatingSystem; [ordered]@{product_type=[int]$o.ProductType;os_version=$o.Version;build_number=$o.BuildNumber;cpu_architectures=@(Get-CimInstance Win32_Processor | ForEach-Object {[int]$_.Architecture});os_64bit=[Environment]::Is64BitOperatingSystem} | ConvertTo-Json -Compress",
        ], { encoding: "utf8", timeout: 30000 }));
        runner.process_architecture = process.arch;
        return verifyServerMxcRefusal(err, {
          runner, version, provider_requests: providerRequests, review_requests: reviews,
          skill_selected: selected, skill_requested: skillRequested, execution_requested: executionRequested,
          tool_result: seenToolOutput, report_exists: existsSync(json), status_exists: existsSync(status),
          session_exists: existsSync(join(config, "sessions")) && readdirSync(join(config, "sessions"), { recursive: true }).length > 0,
        });
      }
      throw new Error(
        host +
          " operator failed: " +
          [err.message, err.stderr, err.stdout]
            .filter(Boolean)
            .map((text) => String(text).slice(-800))
            .join("\n"),
      );
    }
    assert.ok(!(expectServerRefusal && host === "codex"), "Server 2022 unexpectedly admitted the strict MXC operator");
    if (failure) throw failure;
    assert.ok(output.stdout.includes(finish), host + " omitted the final operator message");
    assert.ok(selected && seenToolOutput);
    assert.equal(reviews, 1);
    const report = JSON.parse(readFileSync(json)),
      result = JSON.parse(readFileSync(status));
    assert.deepEqual(report.findings[0].code_location, { file_path: "discount.js", line: 3 });
    assert.equal(result.status, "findings");
    assert.equal(result.report_produced, true);
    assert.equal(result.exit_code, 0);
    return {
      host,
      version,
      operator_sha256: digest(readFileSync(host === "codex" ? codex : claude)),
      reviewer_sha256: digest(readFileSync(claude)),
      ...(process.platform === "win32" && host === "codex" ? { windows_sandbox: "mxc" } : {}),
      selected_directory: relative(home, install).split("\\").join("/"),
      selected_body_sha256: digest(Buffer.from(body)),
      selected_skill_sha256: digest(Buffer.from(skill)),
      executed_sha256: nativeDigest,
      tool_result: true,
      reviewer: "claude",
      review_requests: reviews,
      finding: "discount.js:3",
      status: result.status,
      exit: result.exit_code,
    };
  } catch (error) {
    operatorError = error;
    throw error;
  } finally {
    await finishFixture(operatorError, [
      () => server?.closeAllConnections(),
      () => server?.listening ? new Promise((done, reject) => server.close((error) => error ? reject(error) : done())) : undefined,
      () => {
        if (host === "codex") {
          assert.ok(!existsSync(join(config, ".tmp", "plugins.sync.lock")), "operator started an unrelated plugin sync");
        }
      },
      () => removeFixture(root),
    ]);
  }
}
for (const host of only && !expectServerRefusal ? [only] : ["codex", "claude"]) {
  try {
    console.log(JSON.stringify({ ...(await qualify(host)), cleaned_up: true }));
  } catch (error) {
    // One host's startup failure must not hide the other host's activation result.
    console.error(error);
    process.exitCode = 1;
  }
}
