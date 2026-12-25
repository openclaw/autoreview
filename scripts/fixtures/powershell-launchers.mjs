import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { copyFileSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { promisify } from "node:util";

const execute = promisify(execFile);
const run = (command, args, options, input) => {
  const result = execute(command, args, options);
  result.child.stdin?.end(input);
  return result;
};
function exited(error, code) {
  const state = JSON.stringify({
    code: error.code,
    signal: error.signal,
    signal_type: typeof error.signal,
    killed: error.killed,
    stdout_bytes: Buffer.byteLength(error.stdout || ""),
  });
  assert.ok(Number.isInteger(error.code) && error.code > 0, state);
  assert.equal(error.signal, null, state);
  assert.equal(error.killed, false, state);
  if (code !== undefined) assert.equal(error.code, code, state);
  return true;
}

// Node is a real native child here; its tiny fixture records argv and exits.
// A PowerShell script or cmd alias would exercise different launch semantics.
export async function qualifyPowerShellLaunchers(root, skill, command, env) {
  const base = join(root, "powershell-launchers");
  mkdirSync(base);
  const source = `const result={entry:require("node:path").basename(process.argv[1]),args:process.argv.slice(2)};
    if (process.argv[2] === "read-stdin") result.stdin=require("node:fs").readFileSync(0,"utf8");
    console.log(JSON.stringify(result));
    process.exit(Number(process.env.AUTOREVIEW_TEST_EXIT));`;
  for (const name of ["autoreview", "test-review-harness"]) {
    const args =
      name === "autoreview"
        ? ["native-child.cjs", "argument with spaces", "Straße"]
        : ["-Replay", "case with spaces.json", "-Engine", "codex"];
    const expected =
      name === "autoreview"
        ? { entry: "native-child.cjs", args: args.slice(1) }
        : { entry: "harness", args: ["--replay", "case with spaces.json", "--engine", "codex"] };
    for (const mode of ["absent", "invalid", "native"]) {
      const directory = join(base, name + "-" + mode);
      mkdirSync(directory);
      const script = join(directory, name + ".ps1"),
        executable = join(directory, "autoreview.exe");
      copyFileSync(join(skill, "scripts", name + ".ps1"), script);
      if (mode === "native") copyFileSync(process.execPath, executable);
      if (mode === "invalid") writeFileSync(executable, "not a native executable\n");
      writeFileSync(join(directory, "harness"), source);
      writeFileSync(join(directory, "native-child.cjs"), source);
      for (const pathext of [undefined, ".EXE", ".CMD;.BAT"]) {
        const childEnv = { ...env };
        for (const key of Object.keys(childEnv))
          if (key.toUpperCase() === "PATHEXT") delete childEnv[key];
        if (pathext !== undefined) childEnv.PATHEXT = pathext;
        const invoke = (code, options = args) =>
          run(command, ["-NoProfile", "-NonInteractive", "-File", script, ...options], {
            cwd: directory,
            env: { ...childEnv, AUTOREVIEW_TEST_EXIT: String(code) },
            timeout: 20000,
          });
        if (mode !== "native") {
          await assert.rejects(invoke(0), (error) => exited(error) && !error.stdout.trim());
          continue;
        }
        const success = await invoke(0);
        assert.deepEqual(JSON.parse(success.stdout), expected);
        assert.equal(success.stderr, "");
        if (name === "test-review-harness" && pathext === undefined) {
          for (const flag of ["-Help", "-h"]) {
            const help = await invoke(0, [flag]);
            assert.deepEqual(JSON.parse(help.stdout), { entry: "harness", args: ["--help"] });
          }
        }
        if (name === "autoreview") {
          const payload = "synthetic stdin Straße\nsecond line\n";
          const transferred = await run(
            command,
            ["-NoProfile", "-NonInteractive", "-File", script, "native-child.cjs", "read-stdin"],
            {
              cwd: directory,
              env: { ...childEnv, AUTOREVIEW_TEST_EXIT: "0" },
              timeout: 20000,
            },
            payload,
          );
          assert.equal(JSON.parse(transferred.stdout).stdin.replaceAll("\r\n", "\n"), payload);
        }
        for (const code of [2, 7]) {
          await assert.rejects(
            invoke(code),
            (error) =>
              exited(error, code) &&
              JSON.stringify(JSON.parse(error.stdout)) === JSON.stringify(expected),
          );
        }
        // Verify restoration in the caller, including an absent PATHEXT, and
        // preserve native exits when the caller enables native-error exceptions.
        const call = name === "autoreview" ? "native-child.cjs" : "-Help";
        await assert.rejects(
          run(
            command,
            [
              "-NoProfile",
              "-NonInteractive",
              "-Command",
              "$before=$env:PATHEXT; $PSNativeCommandUseErrorActionPreference=$true; & $env:AUTOREVIEW_TEST_SCRIPT " +
                call +
                "; $code=$LASTEXITCODE; if ($env:PATHEXT -cne $before -or !$PSNativeCommandUseErrorActionPreference) { exit 99 }; exit $code",
            ],
            {
              cwd: directory,
              env: { ...childEnv, AUTOREVIEW_TEST_EXIT: "7", AUTOREVIEW_TEST_SCRIPT: script },
              timeout: 20000,
            },
          ),
          (error) => exited(error, 7),
        );
      }
    }
  }
  console.log(
    JSON.stringify({
      powershell_launchers: true,
      native_exits: [0, 2, 7],
      pathext: ["absent", ".EXE", ".CMD;.BAT"],
      missing_and_invalid_rejected: true,
      caller_environment_restored: true,
      stdin_forwarded: true,
    }),
  );
}
