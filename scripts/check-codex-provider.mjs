import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import {
  copyFileSync,
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:https";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { fileURLToPath } from "node:url";
import { zstdDecompressSync } from "node:zlib";

const args = process.argv.slice(2);
assert.ok(
  args.length === 3 || args.length === 4,
  "usage: node scripts/check-codex-provider.mjs <native> <installed Codex 0.179.0> <git> [--named-only|--hostname-only|--auth-fallback]",
);
const mode = args[3] ?? "--named-only";
assert.ok(["--named-only", "--hostname-only", "--auth-fallback"].includes(mode));
const hostnameOnly = mode === "--hostname-only";
const fallbackOnly = mode === "--auth-fallback";
const windows = process.platform === "win32";
const [native, vendor, git] = args
  .slice(0, 3)
  .map((p) => realpathSync(windows && !existsSync(p) ? p + ".exe" : p));
const root = realpathSync(mkdtempSync(join(tmpdir(), "autoreview-named-provider-")));
const home = join(root, "operator"),
  profile = join(home, ".codex"),
  repo = join(root, "repo"),
  bin = join(root, "bin");
const auth = join(bin, windows ? "route-auth.exe" : "route-auth");
const selected = join(bin, windows ? "route-codex.exe" : "route-codex");
const config = join(profile, "config.toml"),
  events = join(root, "observed");
const report = join(root, "report.json"),
  status = join(root, "status.json");
const content = Array.from(
  { length: 80 },
  (_, i) => "named-route-source-" + String(i).padStart(2, "0"),
);
const secret = "fixture-command-token";
const hostnameToken = "hostFixture123";
const finding = {
  title: "Restore inclusive discount",
  body: "A total of 100 qualifies.",
  priority: "P2",
  confidence: 1,
  category: "regression",
  code_location: { file_path: "discount.js", line: 3 },
  source_attribution: null,
};
const verdict = {
  review_completion: "complete",
  findings: [finding],
  overall_correctness: "patch is incorrect",
  overall_explanation: "The threshold excludes an eligible order.",
  overall_confidence: 1,
};

let server,
  providerError,
  contacts = 0,
  reviews = 0,
  subscriptionReviews = 0,
  behavior = "complete";
async function startProvider() {
  const tlsConfig = join(root, "openssl.cnf");
  writeFileSync(
    tlsConfig,
    "[req]\ndistinguished_name=dn\n[dn]\n[ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign\n" +
      "[server]\nsubjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n",
  );
  const ssl = (...argv) => execFileSync("openssl", argv, { cwd: root, stdio: "pipe" });
  ssl(
    "req",
    "-x509",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-days",
    "1",
    "-subj",
    "/CN=AutoReview Fixture CA",
    "-config",
    tlsConfig,
    "-extensions",
    "ca",
    "-out",
    "ca.pem",
    "-keyout",
    "ca.key",
  );
  ssl(
    "req",
    "-new",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-subj",
    "/CN=loopback",
    "-config",
    tlsConfig,
    "-out",
    "server.csr",
    "-keyout",
    "server.key",
  );
  ssl(
    "x509",
    "-req",
    "-in",
    "server.csr",
    "-CA",
    "ca.pem",
    "-CAkey",
    "ca.key",
    "-set_serial",
    "1",
    "-days",
    "1",
    "-extfile",
    tlsConfig,
    "-extensions",
    "server",
    "-out",
    "server.pem",
  );
  server = createServer(
    { key: readFileSync(join(root, "server.key")), cert: readFileSync(join(root, "server.pem")) },
    async (req, res) => {
      contacts++;
      try {
        const subscription = fallbackOnly && req.url === "/v1/subscription/responses";
        if (req.method !== "POST" || (!subscription && req.url !== "/v1/responses")) {
          res.writeHead(404).end();
          return;
        }
        assert.ok(
          req.headers.authorization === "Bearer " + (subscription ? "unselected-auth-marker" : hostnameOnly ? hostnameToken : secret),
          "provider did not receive the selected synthetic token",
        );
        let bytes = 0;
        const chunks = [];
        for await (const chunk of req) {
          bytes += chunk.length;
          assert.ok(bytes < 4_000_000, "review request exceeded fixture budget");
          chunks.push(chunk);
        }
        const data = Buffer.concat(chunks);
        const body = JSON.parse(req.headers["content-encoding"] === "zstd" ? zstdDecompressSync(data, {maxOutputLength: 4_000_000}) : data);
        assert.doesNotMatch(JSON.stringify(body), /personal-provider-instruction-canary/);
        assert.equal(body.stream, true);
        assert.equal(body.model, "gpt-6.1-sol");
        const source = JSON.stringify(body.input);
        for (const line of [...content, "return total >= 100;", "return total > 100;"]) {
          assert.ok(source.includes(line), "provider is missing selected source: " + line);
        }
        for (const forbidden of [
          secret,
          hostnameToken,
          "unselected-auth-marker",
          "unselected-provider-marker",
          "dirty-tree-marker",
        ]) {
          assert.ok(!source.includes(forbidden), "provider received out-of-scope input");
        }
        reviews++;
        if (subscription) subscriptionReviews++;
        const firstBatch = subscription && behavior === "mutation" && subscriptionReviews === 1;
        if ((subscription && !firstBatch) || (fallbackOnly && behavior === "both-denied")) {
          if (subscription && behavior === "mutation") writeFileSync(join(repo, "discount.js"), "changed during second pass\n");
          const message = behavior === "unsupported"
            ? "The 'gpt-6.1-sol' model is not supported when using Codex with a ChatGPT account."
            : ["unknown-status", "unrelated"].includes(behavior) ? "Fixture rejected unrelated request settings." : "Invalid API key";
          res.writeHead(400, {"Content-Type": "application/json"})
            .end(JSON.stringify({error: {type: "invalid_request_error", message}}));
          return;
        }
        res.writeHead(200, { "Content-Type": "text/event-stream" });
        const event = (data) =>
          res.write("event: " + data.type + "\ndata: " + JSON.stringify(data) + "\n\n");
        const response = { id: "resp_named_route" };
        event({ type: "response.created", response });
        // Leave the first socket open and idle. The installed CLI must retry
        // using the projected idle interval before the outer review deadline.
        if (!hostnameOnly && !fallbackOnly && reviews === 1) return;
        // Codex measures idle time between SSE events. The outer review deadline
        // must still terminate a stream that keeps producing activity.
        const heartbeat = setInterval(() => event({ type: "response.in_progress", response }), 200);
        const finish = setTimeout(
          () => {
            const item = {
              id: "msg_named_route",
              type: "message",
              role: "assistant",
              content: [{ type: "output_text", text: JSON.stringify(verdict) }],
            };
            event({ type: "response.output_item.done", item });
            event({
              type: "response.completed",
              response: {
                ...response,
                usage: { input_tokens: 120, output_tokens: 40, total_tokens: 160 },
              },
            });
            res.end();
          },
          hostnameOnly || fallbackOnly ? 0 : behavior === "deadline" ? 45_000 : 2_600,
        );
        res.once("close", () => {
          clearInterval(heartbeat);
          clearTimeout(finish);
        });
      } catch (error) {
        providerError = error;
        if (!res.headersSent) res.writeHead(400);
        res.end();
      }
    },
  );
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return "https://127.0.0.1:" + server.address().port + "/v1";
}

function routeConfig(url) {
  return (
    [
      'model_provider = "fixture_route"',
      "[model_providers.fixture_route]",
      'name = "Fixture"',
      "base_url = " + JSON.stringify(url),
      'wire_api = "responses"',
      "supports_websockets = false",
      "stream_idle_timeout_ms = 1200",
      "[model_providers.fixture_route.auth]",
      "command = " + JSON.stringify(auth),
      "[model_providers.unselected]",
      'name = "unselected-provider-marker"',
      'wire_api = "responses"',
      'base_url = "https://127.0.0.1:1/unselected"',
      'experimental_bearer_token = "unselected-auth-marker"',
    ].join("\n") + "\n"
  );
}

function hostnameConfig(url, ambiguous = false) {
  return (
    [
      'model_provider = "unselected"',
      "[model_providers.hostname_target]",
      'name = "Inactive HTTPS route"',
      "base_url = " + JSON.stringify(url),
      'wire_api = "responses"',
      "supports_websockets = false",
      "experimental_bearer_token = " + JSON.stringify(hostnameToken),
      "[model_providers.unselected]",
      'name = "unselected-provider-marker"',
      "base_url = " +
        JSON.stringify("https://" + (ambiguous ? "127.0.0.1" : "127.0.0.2") + ":1/other"),
      'wire_api = "responses"',
      "[model_providers.unselected.auth]",
      "command = " + JSON.stringify(auth),
    ].join("\n") + "\n"
  );
}

try {
  mkdirSync(profile, { recursive: true, mode: 0o700 });
  writeFileSync(join(profile, "AGENTS.override.md"), "personal-provider-instruction-canary");
  mkdirSync(bin);
  mkdirSync(repo);
  const scratch = join(root, "temp");
  mkdirSync(scratch, { mode: 0o700 });
  const url = await startProvider();
  const path = (process.env.PATH || "").split(delimiter);
  for (const name of ["bwrap", "sh", "bash", "uname"]) {
    const system = path.map((p) => join(p, name)).find(existsSync);
    if (!windows && system) symlinkSync(realpathSync(system), join(bin, name));
  }
  const minimal = Object.fromEntries(
    Object.entries(process.env).filter(([key]) => /^(SystemRoot|WINDIR|LANG)$/i.test(key)),
  );
  const env = {
    ...minimal,
    HOME: home,
    USERPROFILE: home,
    CODEX_HOME: profile,
    TMPDIR: scratch,
    TMP: scratch,
    TEMP: scratch,
    PATH: bin,
    AUTOREVIEW_UNRELATED_SECRET: "synthetic-sentinel",
  };
  assert.equal(
    execFileSync(vendor, ["--version"], { env, encoding: "utf8", stdio: "pipe" }).trim(),
    "codex-cli 0.179.0",
  );
  execFileSync(
    "rustc",
    [
      "--edition=2024",
      fileURLToPath(new URL("./fixtures/named-provider-cli.rs", import.meta.url)),
      "-o",
      selected,
    ],
    {
      env: {
        ...process.env,
        ROUTE_TEST_ROOT: root,
        ROUTE_TEST_CODEX: vendor,
        ROUTE_TEST_GIT: git,
        ROUTE_TEST_URL: url,
        ROUTE_TEST_MODE: mode,
        ROUTE_TEST_BEARER: hostnameToken,
      },
      stdio: "pipe",
    },
  );
  copyFileSync(selected, auth);
  if (windows) copyFileSync(selected, join(bin, "git.exe"));
  else symlinkSync(git, join(bin, "git"));
  writeFileSync(join(home, "route-token"), secret, { mode: 0o600 });
  writeFileSync(
    join(profile, "auth.json"),
    JSON.stringify({ OPENAI_API_KEY: "unselected-auth-marker" }),
    { mode: 0o600 },
  );
  const runGit = (...argv) =>
    execFileSync(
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
        ...argv,
      ],
      { cwd: repo, env, stdio: "pipe" },
    );
  runGit("init", "--template=");
  const filename = join(repo, "discount.js");
  const good = "function discount(total) {\n  // inclusive\n  return total >= 100;\n}\n";
  writeFileSync(filename, good);
  runGit("add", ".");
  runGit("commit", "-qm", "Inclusive threshold");
  writeFileSync(filename, good.replace(">= 100", "> 100"));
  writeFileSync(join(repo, "delivery.txt"), content.join("\n") + "\n");
  runGit("add", ".");
  runGit("commit", "-qm", "Change threshold");
  writeFileSync(filename, "dirty-tree-marker\n");
  async function run(selectors, seconds, data = routeConfig(url), permission = 0o600) {
    writeFileSync(config, data, { mode: 0o600 });
    if (!windows) chmodSync(config, permission);
    const child = spawn(
      native,
      [
        "--mode",
        "commit",
        "--commit",
        "HEAD",
        "--engine",
        "codex",
        "--codex-bin",
        selected,
        ...selectors,
        "--model",
        "gpt-6.1-sol",
        ...(fallbackOnly ? [] : ["--codex-no-fallback"]),
        "--max-priority",
        "P3",
        "--expect-findings",
        "--engine-timeout-seconds",
        String(seconds),
        "--json-output",
        report,
        "--status-output",
        status,
      ],
      { env, cwd: repo, stdio: ["ignore", "pipe", "pipe"], timeout: (seconds + 30) * 1000 },
    );
    let diagnostics = "";
    for (const stream of [child.stdout, child.stderr])
      stream.on("data", (b) => {
        diagnostics = (diagnostics + b).slice(-4000);
      });
    const [code, signal] = await once(child, "close");
    if (providerError) throw providerError;
    assert.equal(signal, null, "fixture watchdog interrupted the review");
    for (const marker of [secret, hostnameToken, "unselected-auth-marker", "synthetic-sentinel"]) {
      assert.ok(!diagnostics.includes(marker), "review diagnostics exposed a synthetic credential");
    }
    return { code, diagnostics };
  }
  function refused(result, reason) {
    assert.notEqual(result.code, 0, reason + " was admitted");
    assert.equal(contacts, 0, reason + " reached the provider");
    assert.ok(
      !existsSync(events),
      reason + " reached reviewer execution or command authentication",
    );
  }
  function completed(result) {
    assert.equal(result.code, 0, result.diagnostics);
    assert.equal(JSON.parse(readFileSync(status)).status, "findings");
    const bytes = readFileSync(report);
    assert.deepEqual(JSON.parse(bytes).findings, [finding]);
    for (const file of [bytes, readFileSync(status)]) {
      for (const marker of [
        secret,
        hostnameToken,
        "unselected-auth-marker",
        "synthetic-sentinel",
      ]) {
        assert.ok(!file.includes(marker), "published review exposed a synthetic credential");
      }
    }
    assert.match(readFileSync(config, "utf8"), /discarded/);
    return bytes;
  }

  if (fallbackOnly) {
    const login = join(profile, "auth.json");
    const scenario = async (name, selectors = [], config = routeConfig(url)) => {
      behavior = name;
      subscriptionReviews = 0;
      writeFileSync(join(root, "scenario"), name);
      rmSync(events, {force:true});
      const result = await run(selectors, 45, config);
      const observed = existsSync(events) ? readFileSync(events, "utf8").trim().split("\n") : [];
      const launches = observed.filter(e => e !== "auth");
      return {result, launches, usedHelper: observed.includes("auth"), status: JSON.parse(readFileSync(status))};
    };
    rmSync(login);
    // Codex login status checks saved authentication independently of an exec
    // API key. The selected provider must receive only its own credential.
    env.CODEX_API_KEY = "synthetic-unselected-key";
    const loggedOut = await scenario("logged-out");
    completed(loggedOut.result);
    assert.deepEqual(loggedOut.launches, ["login-status", "exec"]);
    assert.equal(loggedOut.usedHelper, true);
    assert.equal(loggedOut.status.usage.attempts, 1);
    delete env.CODEX_API_KEY;
    writeFileSync(login, JSON.stringify({OPENAI_API_KEY:"unselected-auth-marker"}), {mode:0o600});
    for (const name of ["auth-denied","unsupported"]) {
      const switched = await scenario(name);
      completed(switched.result);
      assert.deepEqual(switched.launches, ["login-status", "subscription", "exec"]);
      assert.equal(switched.usedHelper, true);
      assert.equal(switched.status.usage.attempts, 2);
      assert.equal(switched.status.usage.partial_attempts, 1);
      assert.equal(switched.status.usage.tokens.input_tokens, 131);
      assert.equal(switched.status.usage.tokens.output_tokens, 43);
    }
    const prior = readFileSync(report);
    writeFileSync(join(repo, "batch-notes.txt"), Array.from({length:1000}, (_,i) => `fixture row ${i} ${"x".repeat(48)}\n`).join(""));
    for (const [name, selectors, config, expected] of [
      ["unrelated", [], routeConfig(url), ["login-status", "subscription"]],
      ["unknown-status", [], routeConfig(url), ["login-status", "subscription"]],
      ["pinned", ["--codex-no-fallback"], routeConfig(url), ["subscription"]],
      ["invalid-route", [], routeConfig(url).replace("stream_idle_timeout_ms = 1200","unqualified_field = true"), ["subscription"]],
      ["both-denied", [], routeConfig(url), ["login-status", "subscription", "exec"]],
      ["mutation", ["--dataset","batch-notes.txt","--max-prompt-bytes","20000"], routeConfig(url),
        ["login-status", "subscription", "subscription"]],
    ]) {
      const attempt = await scenario(name, selectors, config);
      assert.notEqual(attempt.result.code, 0, name);
      assert.deepEqual(attempt.launches, expected, name);
      assert.equal(attempt.usedHelper, name === "both-denied", name);
      assert.equal(attempt.status.usage.attempts, ["both-denied","mutation"].includes(name) ? 2 : 1);
      assert.equal(attempt.status.usage.tokens.input_tokens, name === "mutation" ? 131 : 11);
      if (name === "mutation") assert.equal(attempt.status.reason, "source_changed");
      assert.deepEqual(readFileSync(report), prior);
    }
    console.log("Codex login status, same-model provider retry, billed attempts, source revalidation, and fallback refusals passed.");
  } else if (hostnameOnly) {
    const route = ["--codex-route", "127.0.0.1"];
    if (windows) {
      refused(await run(route, 45, hostnameConfig(url)), "Windows hostname selection");
      console.log(
        "Windows refused hostname selection before reviewer execution or provider contact.",
      );
    } else {
      refused(await run(route, 45, hostnameConfig(url, true)), "ambiguous provider hostname");
      refused(await run(route, 45, hostnameConfig(url), 0o666), "writable provider configuration");
      refused(
        await run(
          [...route, "--codex-config", "model_provider=unselected"],
          45,
          hostnameConfig(url),
        ),
        "combined provider selectors",
      );
      completed(await run(route, 45, 'cli_auth_credentials_store="keyring"\n' + hostnameConfig(url)));
      assert.equal(
        reviews,
        1,
        "hostname review must reach the uniquely selected provider exactly once",
      );
      assert.deepEqual(readFileSync(events, "utf8").trim().split("\n"), ["private-bearer", "exec"]);
      console.log(
        "Hostname-selected HTTPS review delivered the complete change through the inactive provider and kept its bearer outside the model sandbox.",
      );
    }
  } else {
    const selector = ["--codex-config", "model_provider=fixture_route"];
    refused(
      await run(["--codex-config", "model_provider=different_route"], 45),
      "unselected named route",
    );
    const previous = completed(await run(selector, 45, 'cli_auth_credentials_store="keyring"\n' + routeConfig(url)));
    assert.equal(reviews, 2, "the installed provider did not retry the idle response");
    assert.ok(readFileSync(events, "utf8").includes("auth\n"));
    behavior = "deadline";
    const deadline = await run(selector, 10);
    assert.notEqual(deadline.code, 0);
    assert.equal(reviews, 3, "deadline expired before provider execution");
    const failed = JSON.parse(readFileSync(status));
    assert.equal(failed.timed_out, true);
    assert.equal(failed.report_produced, false);
    assert.deepEqual(readFileSync(report), previous);
    console.log(
      "Named Codex HTTPS route delivered every source line, kept command auth isolated, refused the wrong selector and preserved the prior report at the absolute deadline.",
    );
  }
} finally {
  if (server) {
    server.closeAllConnections();
    await new Promise((done) => server.close(done));
  }
  rmSync(root, { recursive: true, force: true });
}
