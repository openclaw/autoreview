import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { join } from "node:path";

function keychainPaths(stdout) {
  // security prints literal quoted paths, or <NULL> for an unset domain.
  const text = stdout.trim();
  if (!text || text === "<NULL>") return [];
  return text.split(/\r?\n/).map(line => {
    const path = line.trim();
    assert.ok(path.startsWith('"') && path.endsWith('"'), "unexpected keychain path");
    return path.slice(1, -1);
  });
}

// A GitHub-hosted macOS runner can start without a default login keychain.
export async function withHostedKeychain(home, env, exercise) {
  if (process.platform !== "darwin" || process.env.GITHUB_ACTIONS !== "true" ||
      process.env.RUNNER_ENVIRONMENT !== "github-hosted") return exercise();
  const exe = "/usr/bin/security";
  const options = { env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], timeout: 15000 };
  const security = (...args) => execFileSync(exe, args, options);
  const search = keychainPaths(security("list-keychains", "-d", "user"));
  const prior = spawnSync(exe, ["default-keychain", "-d", "user"], options);
  if (prior.error) throw prior.error;
  if (prior.status !== 0) assert.match(prior.stderr, /default keychain could not be found/i);
  const previous = prior.status === 0 ? keychainPaths(prior.stdout) : [];
  assert.ok(previous.length <= 1);

  const fixture = join(home, "fixture.keychain-db");
  const password = "public-fixture-password";
  security("create-keychain", "-p", password, fixture);
  try {
    security("list-keychains", "-d", "user", "-s", fixture, ...search);
    security("default-keychain", "-d", "user", "-s", fixture);
    security("unlock-keychain", "-p", password, fixture);
    return await exercise();
  } finally {
    try {
      security("default-keychain", "-d", "user", "-s", ...previous);
    } finally {
      try {
        security("list-keychains", "-d", "user", "-s", ...search);
      } finally {
        security("delete-keychain", fixture);
      }
    }
  }
}
