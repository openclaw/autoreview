import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { finishFixture } from "./qualification.mjs";

function keychainPaths(stdout) {
  // security prints literal quoted paths, or <NULL> for an unset domain.
  const text = stdout.trim();
  if (!text || text === "<NULL>") return [];
  return text.split(/\r?\n/).map((line) => {
    const path = line.trim();
    assert.ok(path.startsWith('"') && path.endsWith('"'), "unexpected keychain path");
    return path.slice(1, -1);
  });
}

// The injected domain driver lets tests model Security.framework without ever
// changing the test machine's keychains. Only the hosted wrapper runs security.
export async function withKeychainDomain(home, exercise, { run, mkdir, exists }) {
  // DLDBListCFPref.cpp:280-315 ignores failed preference writes. The private
  // parent must exist before selecting the fixture keychain for the real login.
  mkdir(join(home, "Library", "Preferences"), { recursive: true, mode: 0o700 });
  const checked = (args) => {
    const result = run(args);
    if (result.error) throw result.error;
    assert.equal(result.signal, null, "security command interrupted");
    return result;
  };
  const security = (...args) => {
    const result = checked(args);
    assert.equal(result.status, 0, "security " + args[0] + " failed: " + result.stderr.trim());
    return result.stdout;
  };
  const defaultKeychain = () => {
    const result = checked(["default-keychain", "-d", "user"]);
    if (result.status === 0) return keychainPaths(result.stdout);
    assert.ok(Number.isInteger(result.status) && result.status > 0);
    assert.equal(result.stdout.trim(), "");
    assert.match(result.stderr, /default keychain could not be found/i);
    return [];
  };
  const search = keychainPaths(security("list-keychains", "-d", "user"));
  const previous = defaultKeychain();
  assert.ok(previous.length <= 1);
  const fixture = join(home, "fixture.keychain-db");
  const password = "public-fixture-password";
  assert.equal(exists(fixture), false, "fixture keychain already exists");
  let primaryError;
  try {
    security("create-keychain", "-p", password, fixture);
    security("list-keychains", "-d", "user", "-s", fixture, ...search);
    security("default-keychain", "-d", "user", "-s", fixture);
    security("unlock-keychain", "-p", password, fixture);
    assert.deepEqual(defaultKeychain(), [fixture], "fixture default was not selected");
    assert.deepEqual(
      keychainPaths(security("list-keychains", "-d", "user")),
      [fixture, ...search],
      "fixture search list was not selected",
    );
    return await exercise();
  } catch (error) {
    primaryError = error;
    throw error;
  } finally {
    await finishFixture(primaryError, [
      () =>
        previous.length ? security("default-keychain", "-d", "user", "-s", previous[0]) : undefined,
      // StorageManager.cpp:945-961 clears a deleted default. An empty -s does
      // not express this operation and fails on runners with no prior default.
      () => security("delete-keychain", fixture),
      () => security("list-keychains", "-d", "user", "-s", ...search),
      () => assert.deepEqual(defaultKeychain(), previous, "prior default was not restored"),
      () =>
        assert.deepEqual(
          keychainPaths(security("list-keychains", "-d", "user")),
          search,
          "prior search list was not restored",
        ),
      () => assert.equal(exists(fixture), false, "fixture keychain was not deleted"),
    ]);
  }
}

// A GitHub-hosted macOS runner can start without a default login keychain.
export async function withHostedKeychain(home, env, exercise) {
  if (process.platform !== "darwin") return exercise();
  assert.ok(
    process.env.GITHUB_ACTIONS === "true" && process.env.RUNNER_ENVIRONMENT === "github-hosted",
    "macOS keyring qualification requires an isolated GitHub-hosted runner",
  );
  assert.equal(env.HOME, home);
  assert.equal(env.CODEX_HOME, join(home, ".codex"));
  const options = { env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], timeout: 15000 };
  return withKeychainDomain(home, exercise, {
    run: (args) => spawnSync("/usr/bin/security", args, options),
    mkdir: mkdirSync,
    exists: existsSync,
  });
}
