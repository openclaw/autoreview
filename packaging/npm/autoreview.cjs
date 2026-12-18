#!/usr/bin/env node
const { spawn } = require("node:child_process");
const { dirname, join } = require("node:path");

const manifest = require("./package.json");
const platformPackage = "@openclaw/autoreview-" + process.platform + "-" + process.arch;
let executable;
try {
  const entry = require.resolve(platformPackage + "/package.json");
  if (require(entry).version !== manifest.version) {
    throw new Error("version mismatch");
  }
  executable = join(dirname(entry), "bin", process.platform === "win32" ? "autoreview.exe" : "autoreview");
} catch {
  process.stderr.write(`autoreview: matching ${platformPackage}@${manifest.version} is missing; install with optional dependencies enabled or use a matching native archive.\n`);
  process.exit(1);
}

const child = spawn(executable, process.argv.slice(2), { stdio: "inherit" });
const forward = new Map();
for (const signal of ["SIGINT", "SIGTERM"]) {
  const listener = () => child.kill(signal);
  forward.set(signal, listener);
  process.on(signal, listener);
}
child.on("error", (error) => {
  process.stderr.write(`autoreview: ${error.message}\n`);
  process.exitCode = 1;
});
child.on("exit", (code, signal) => {
  for (const [name, listener] of forward) process.removeListener(name, listener);
  if (signal) process.kill(process.pid, signal);
  else process.exitCode = code ?? 1;
});
