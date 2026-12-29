import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { promisify } from "node:util";

const execute = promisify(execFile);
const run = (command, args, options, input) => {
  // The CI launcher is noninteractive, so hide the subprocess console.
  const result = execute(command, args, { ...options, windowsHide: true });
  result.child.stdin?.end(input);
  return result;
};
function exited(error, code, context = {}) {
  const state = JSON.stringify({
    ...context,
    code: error.code,
    signal: error.signal,
    signal_type: typeof error.signal,
    killed: error.killed,
    stdout_bytes: Buffer.byteLength(error.stdout || ""),
    stderr_bytes: Buffer.byteLength(error.stderr || ""),
  });
  assert.ok(Number.isInteger(error.code) && error.code > 0, state);
  assert.equal(error.signal, null, state);
  assert.equal(error.killed, false, state);
  if (code !== undefined) assert.equal(error.code, code, state);
  return true;
}

async function accessViolationProcess(command, executable, pid, started, env) {
  // PowerShell can relay its child's NTSTATUS. Match only this shell PID or
  // the fixture executable path, and emit labels instead of event contents.
  const query = `
    $ErrorActionPreference = 'Stop'
    $filter = @{ LogName = 'Application'; ProviderName = 'Application Error'; Id = 1000;
                 StartTime = [DateTimeOffset]::Parse($env:AUTOREVIEW_TEST_STARTED).LocalDateTime }
    try { $events = Get-WinEvent -FilterHashtable $filter -MaxEvents 32 } catch {
        if ($_.FullyQualifiedErrorId -like 'NoMatchingEventsFound,*') { exit 0 }
        throw
    }
    foreach ($event in $events) {
        $fields = @{}
        foreach ($field in ([xml]$event.ToXml()).Event.EventData.Data) {
            $fields[$field.GetAttribute('Name')] = $field.InnerText
        }
        if ($fields.ExceptionCode -notmatch '^(0x)?c0000005$') { continue }
        if ($fields.AppPath -ieq $env:AUTOREVIEW_TEST_EXECUTABLE) { 'native-child'; continue }
        if ($fields.AppPath -ieq $env:AUTOREVIEW_TEST_POWERSHELL -and
            ($fields.ProcessId -replace '^0x0*', '') -ieq $env:AUTOREVIEW_TEST_PID_HEX) { 'powershell' }
    }
  `;
  try {
    const { stdout } = await run(command, ["-NoProfile", "-NonInteractive", "-Command", query], {
      env: {
        ...env,
        AUTOREVIEW_TEST_EXECUTABLE: executable,
        AUTOREVIEW_TEST_POWERSHELL: command,
        AUTOREVIEW_TEST_PID_HEX: pid?.toString(16) ?? "",
        AUTOREVIEW_TEST_STARTED: started,
      },
      timeout: 5000,
      maxBuffer: 4096,
    });
    const matches = stdout.trim().split(/\s+/).filter((name) => name === "native-child" || name === "powershell");
    return [...new Set(matches)].sort().join(",") || "no-matching-event";
  } catch {
    return "unavailable";
  }
}

// Node is a real native child here; its tiny fixture records argv and exits.
// A PowerShell script or cmd alias would exercise different launch semantics.
export async function qualifyPowerShellLaunchers(root, skill, command, env) {
  const base = join(root, "powershell-launchers");
  mkdirSync(base);
  const source = `const started=process.env.AUTOREVIEW_TEST_CHILD_STARTED;
    if (started) require("node:fs").writeFileSync(started,"started",{flag:"wx"});
    const result={entry:require("node:path").basename(process.argv[1]),args:process.argv.slice(2)};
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
      for (const [row, pathext] of [undefined, ".EXE", ".CMD;.BAT"].entries()) {
        const childEnv = { ...env };
        for (const key of Object.keys(childEnv))
          if (key.toUpperCase() === "PATHEXT") delete childEnv[key];
        if (pathext !== undefined) childEnv.PATHEXT = pathext;
        const invoke = (code, options = args, startedFile) =>
          run(command, ["-NoProfile", "-NonInteractive", "-File", script, ...options], {
            cwd: directory,
            env: {
              ...childEnv,
              AUTOREVIEW_TEST_EXIT: String(code),
              AUTOREVIEW_TEST_CHILD_STARTED: startedFile ?? "",
            },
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
          // pwsh -File reads its outer stdin in the host's input code page.
          const payload = "synthetic stdin with spaces\nsecond line\n";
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

          // Pass Unicode as PowerShell strings and make the native pipe UTF-8.
          const lines = ["synthetic stdin Straße", "second line"];
          const piped = await run(
            command,
            [
              "-NoProfile",
              "-NonInteractive",
              "-Command",
              "$OutputEncoding = [Text.UTF8Encoding]::new($false); " +
                "[Console]::OutputEncoding = $OutputEncoding; " +
                "(ConvertFrom-Json -InputObject $env:AUTOREVIEW_TEST_LINES) | " +
                "& $env:AUTOREVIEW_TEST_SCRIPT native-child.cjs read-stdin; exit $LASTEXITCODE",
            ],
            {
              cwd: directory,
              env: {
                ...childEnv,
                AUTOREVIEW_TEST_EXIT: "0",
                AUTOREVIEW_TEST_LINES: JSON.stringify(lines),
                AUTOREVIEW_TEST_SCRIPT: script,
              },
              timeout: 20000,
            },
          );
          assert.equal(JSON.parse(piped.stdout).stdin.replaceAll("\r\n", "\n"), lines.join("\n") + "\n");
        }
        for (const code of [2, 7]) {
          const marker = join(directory, `child-started-${row}-${code}`);
          const started = new Date().toISOString();
          const attempt = invoke(code, args, marker);
          const error = await attempt.then(
            () => assert.fail(`${name} unexpectedly succeeded with requested exit ${code}`),
            (error) => error,
          );
          const context = {
            launcher: name,
            pathext: pathext ?? "absent",
            expected_exit: code,
            child_started: existsSync(marker),
          };
          if (Number.isInteger(error.code) && (error.code >>> 0) === 0xc0000005) {
            context.faulting_process = await accessViolationProcess(command, executable, attempt.child.pid, started, childEnv);
          }
          exited(error, code, context);
          assert.ok(context.child_started, JSON.stringify(context));
          assert.deepEqual(JSON.parse(error.stdout), expected, JSON.stringify(context));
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
