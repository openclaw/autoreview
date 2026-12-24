import assert from "node:assert/strict";
import { createHmac } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

// All identities and endpoints belong to this loopback fixture. The installed
// CLI still owns policy lookup, refresh locking and credential replacement.
const segment = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
const head = segment({ alg: "HS256", typ: "JWT" });
const payload = segment({
  "https://api.openai.com/auth": {
    chatgpt_plan_type: "enterprise",
    chatgpt_account_id: "fixture-workspace",
  },
});
const signature = createHmac("sha256", "local mock issuer")
  .update(head + "." + payload)
  .digest("base64url");
const idToken = [head, payload, signature].join(".");

export function loginEndpoints(req, res, state) {
  if (req.url === "/oauth/token") {
    assert.equal(req.method, "POST");
    state.refresh++;
    res.writeHead(200, { "Content-Type": "application/json" }).end(
      JSON.stringify({
        id_token: idToken,
        access_token: "fixture-refreshed",
        refresh_token: "fixture-rotated",
      }),
    );
    return true;
  }
  if (req.url === "/backend-api/wham/config/bundle") {
    assert.equal(req.method, "GET");
    assert.equal(req.headers["chatgpt-account-id"], "fixture-workspace");
    assert.ok(
      ["Bearer fixture-workspace-token", "Bearer fixture-refreshed"].includes(
        req.headers.authorization,
      ),
    );
    state.policy++;
    const managed = state.deny
      ? [
          {
            id: "fixture",
            name: "Workspace network",
            contents: "[application.network]\nenabled = true",
          },
        ]
      : [];
    res
      .writeHead(200, { "Content-Type": "application/json" })
      .end(JSON.stringify({ requirements_toml: { enterprise_managed: managed } }));
    return true;
  }
  return false;
}

export async function qualifyFileLogin({ env, home, repo, review, jsonPath, state, requests }) {
  const external = join(home, ".codex");
  mkdirSync(external);
  const auth = join(external, "auth.json"),
    config = join(external, "config.toml");
  const save = (v) => writeFileSync(auth, JSON.stringify(v), { mode: 0o600 });
  try {
    save({ OPENAI_API_KEY: "fixture-file" });
    writeFileSync(config, 'cli_auth_credentials_store="file"\nforced_login_method="api"\n');
    delete env.CODEX_API_KEY;
    let result = await review("login-file");
    assert.equal(result.code, 0, result.diagnostic);
    const previous = readFileSync(jsonPath);
    env.CODEX_API_KEY = "fixture";
    result = await review("login-both");
    assert.equal(result.code, 0, result.diagnostic);
    writeFileSync(
      config,
      'cli_auth_credentials_store="file"\nforced_chatgpt_workspace_id=["fixture-workspace"]\n',
    );
    save({
      auth_mode: "chatgpt",
      tokens: {
        id_token: idToken,
        access_token: "fixture-workspace-token",
        refresh_token: "fixture-refresh",
        account_id: "fixture-workspace",
      },
      last_refresh: "2099-01-01T00:00:00Z",
    });
    state.deny = true;
    const calls = requests(),
      policies = state.policy;
    result = await review("login-denied");
    assert.notEqual(result.code, 0);
    assert.ok(state.policy > policies, result.diagnostic);
    assert.equal(requests(), calls);
    assert.deepEqual(readFileSync(jsonPath), previous);
    state.deny = false;
    save({
      auth_mode: "chatgpt",
      tokens: {
        id_token: idToken,
        access_token: "fixture-workspace-token",
        refresh_token: "fixture-refresh",
        account_id: "fixture-workspace",
      },
      last_refresh: "2001-01-01T00:00:00Z",
    });
    const refresh = state.refresh;
    result = await review("login-refresh");
    assert.equal(result.code, 0, result.diagnostic);
    assert.ok(state.refresh > refresh);
    assert.equal(JSON.parse(readFileSync(auth)).tokens.refresh_token, "fixture-rotated");
    const refreshed = state.refresh;
    result = await review("login-reuse");
    assert.equal(result.code, 0, result.diagnostic);
    assert.equal(state.refresh, refreshed);
    delete env.CODEX_API_KEY;
    writeFileSync(
      config,
      'cli_auth_credentials_store="file"\nforced_chatgpt_workspace_id=[" ", " fixture-workspace "]\n',
    );
    result = await review("login-subscription");
    assert.equal(result.code, 0, result.diagnostic);
    assert.equal(state.refresh, refreshed);
    env.CODEX_API_KEY = "fixture";
    const saved = readFileSync(auth);
    const namespaceConfig = (store) => writeFileSync(config,
      `cli_auth_credentials_store="${store}"\nmodel_provider="fixture-config-must-be-ignored"\n`);
    const beforePolicy = state.policy;
    for (const store of ["keyring", "auto"]) {
      namespaceConfig(store);
      for (const withKey of [true, false]) {
        if (withKey) env.CODEX_API_KEY = "fixture";
        else delete env.CODEX_API_KEY;
        const before = requests();
        // The launcher verifies Codex's namespace and options, then stops at
        // the keychain boundary. Qualification never opens a host keychain.
        result = await review(`login-namespace-${store}-${withKey ? "key" : "saved"}`);
        assert.notEqual(result.code, 0);
        assert.equal(readFileSync(join(dirname(home), "ready"), "utf8"), store);
        assert.equal(requests(), before);
      }
    }
    namespaceConfig("ephemeral");
    env.CODEX_API_KEY = "fixture";
    const beforeEphemeral = requests();
    result = await review("login-namespace-ephemeral-key");
    assert.equal(result.code, 0, result.diagnostic);
    assert.equal(requests(), beforeEphemeral + 1);
    delete env.CODEX_API_KEY;
    const rejected = state.unauthenticated;
    result = await review("login-namespace-ephemeral-saved");
    assert.notEqual(result.code, 0);
    assert.ok(state.unauthenticated > rejected, "the stale saved file must not authenticate Codex");
    assert.equal(result.status.timed_out, false);
    assert.equal(requests(), beforeEphemeral + 1);
    assert.deepEqual(saved, readFileSync(auth));
    assert.equal(state.policy, beforePolicy);
    env.CODEX_API_KEY = "fixture";
    namespaceConfig("unknown");
    const beforeInvalid = requests();
    assert.notEqual((await review("login-refused")).code, 0);
    assert.equal(requests(), beforeInvalid);
    writeFileSync(config, 'cli_auth_credentials_store="file"\n');
    for (const bytes of ["invalid-json", "[]", Buffer.alloc(1000001, 32)]) {
      writeFileSync(auth, bytes);
      const before = requests();
      assert.notEqual((await review("login-refused")).code, 0);
      assert.equal(requests(), before);
    }
    rmSync(auth);
    const outside = join(home, "synthetic-login");
    writeFileSync(outside, JSON.stringify({ OPENAI_API_KEY: "fixture-file" }));
    symlinkSync(outside, auth, "file");
    const beforeLink = requests();
    assert.notEqual((await review("login-refused")).code, 0);
    assert.equal(requests(), beforeLink);
    env.CODEX_HOME = repo;
    const before = requests();
    assert.notEqual((await review("login-refused")).code, 0);
    assert.equal(requests(), before);
    console.log(
      JSON.stringify({
        codex_file_login: true,
        managed_policy_denial: true,
        credential_refresh_persisted: true,
        ephemeral_exec: true,
        keyring_and_auto_launch_contract: true,
        os: process.platform,
      }),
    );
  } finally {
    delete env.CODEX_HOME;
    env.CODEX_API_KEY = "fixture";
    state.deny = false;
    rmSync(external, { recursive: true, force: true });
  }
}
