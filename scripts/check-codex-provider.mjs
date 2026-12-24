import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import {
  copyFileSync,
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

const args = process.argv.slice(2);
assert.equal(
  args.length,
  3,
  "usage: node scripts/check-codex-provider.mjs <native> <installed Codex 0.179.0> <git>",
);
const windows = process.platform === "win32";
const [native, vendor, git] = args.map((p) =>
  realpathSync(windows && !existsSync(p) ? p + ".exe" : p),
);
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
        if (req.method !== "POST" || req.url !== "/v1/responses") {
          res.writeHead(404).end();
          return;
        }
        assert.ok(
          req.headers.authorization === "Bearer " + secret,
          "provider did not receive the command's synthetic token",
        );
        let bytes = 0;
        const chunks = [];
        for await (const chunk of req) {
          bytes += chunk.length;
          assert.ok(bytes < 4_000_000, "review request exceeded fixture budget");
          chunks.push(chunk);
        }
        const body = JSON.parse(Buffer.concat(chunks));
        assert.equal(body.stream, true);
        assert.equal(body.model, "gpt-6.1-sol");
        const source = JSON.stringify(body.input);
        for (const line of [...content, "return total >= 100;", "return total > 100;"]) {
          assert.ok(source.includes(line), "provider is missing selected source: " + line);
        }
        for (const forbidden of [
          secret,
          "unselected-auth-marker",
          "unselected-provider-marker",
          "dirty-tree-marker",
        ]) {
          assert.ok(!source.includes(forbidden), "provider received out-of-scope input");
        }
        reviews++;
        res.writeHead(200, { "Content-Type": "text/event-stream" });
        const event = (data) =>
          res.write("event: " + data.type + "\ndata: " + JSON.stringify(data) + "\n\n");
        const response = { id: "resp_named_route" };
        event({ type: "response.created", response });
        // Leave the first socket open and idle. The installed CLI must retry
        // using the projected idle interval before the outer review deadline.
        if (reviews === 1) return;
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
          behavior === "deadline" ? 45_000 : 2_600,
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

try {
  mkdirSync(profile, { recursive: true, mode: 0o700 });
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
  async function run(route, seconds) {
    writeFileSync(config, routeConfig(url), { mode: 0o600 });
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
        "--codex-config",
        "model_provider=" + route,
        "--model",
        "gpt-6.1-sol",
        "--codex-no-fallback",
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
    for (const marker of [secret, "unselected-auth-marker", "synthetic-sentinel"]) {
      assert.ok(!diagnostics.includes(marker), "review diagnostics exposed a synthetic credential");
    }
    return { code, diagnostics };
  }
  const wrong = await run("different_route", 45);
  assert.notEqual(wrong.code, 0);
  assert.equal(contacts, 0, "an unselected route reached the provider");
  assert.ok(
    !existsSync(events),
    "an unselected route reached reviewer execution or command authentication",
  );
  const result = await run("fixture_route", 45);
  assert.equal(result.code, 0, result.diagnostics);
  assert.equal(reviews, 2, "the installed provider did not retry the idle response");
  assert.equal(JSON.parse(readFileSync(status)).status, "findings");
  const previous = readFileSync(report);
  assert.deepEqual(JSON.parse(previous).findings, [finding]);
  for (const file of [previous, readFileSync(status)]) {
    for (const marker of [secret, "unselected-auth-marker", "synthetic-sentinel"]) {
      assert.ok(!file.includes(marker), "published review exposed a synthetic credential");
    }
  }
  assert.ok(readFileSync(events, "utf8").includes("auth\n"));
  assert.match(readFileSync(config, "utf8"), /discarded/);
  behavior = "deadline";
  const deadline = await run("fixture_route", 10);
  assert.notEqual(deadline.code, 0);
  assert.equal(reviews, 3, "deadline expired before provider execution");
  const failed = JSON.parse(readFileSync(status));
  assert.equal(failed.timed_out, true);
  assert.equal(failed.report_produced, false);
  assert.deepEqual(readFileSync(report), previous);
  console.log(
    "Named Codex HTTPS route delivered every source line, kept command auth isolated, refused the wrong selector and preserved the prior report at the absolute deadline.",
  );
} finally {
  if (server) {
    server.closeAllConnections();
    await new Promise((done) => server.close(done));
  }
  rmSync(root, { recursive: true, force: true });
}
