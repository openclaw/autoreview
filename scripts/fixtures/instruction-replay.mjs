import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmdirSync, writeFileSync } from "node:fs";
import { basename, delimiter, join } from "node:path";
import { promisify } from "node:util";
import { qualifyPowerShellLaunchers } from "./powershell-launchers.mjs";

const execute = promisify(execFile);
const run = (command, args, options) => {
  const result = execute(command, args, { ...options, windowsHide: true });
  // These invocations supply no input; the noninteractive child must see EOF.
  result.child.stdin?.end();
  return result;
};
const revised = "--consider=boundary\n" + "check the threshold. ".repeat(7500);
const expected = ["FiXtUrE Straße", "missing replay label"];

export function replayResponse(kind, request, good, bad, observations) {
  const prompt = request.input.flatMap(item => Array.isArray(item.content) ? item.content : [])
    .find(part => part.type === "input_text" && part.text.includes("return total > 100;"))?.text;
  assert.ok(prompt, "replay did not deliver the committed change");
  assert.ok(prompt.includes("# Commit summary") && prompt.includes("Author:") && prompt.includes("1 file changed"),
    "replay omitted commit metadata or the diffstat");
  assert.match(prompt, /(?:replay|break) threshold/, "replay omitted the reviewed commit subject");
  for (const label of expected) assert.ok(!prompt.includes(label), "replay sent its scoring labels");
  const changed = prompt.includes(revised);
  observations.push(changed ? prompt.replace(revised + "\n", "") : prompt);
  if (kind === "replay-incomplete") return {...good, review_completion:"incomplete"};
  if (!changed) return good;
  return {...bad, findings:[{...bad.findings[0], title:"Fixture STRASSE threshold"}]};
}

export async function qualifyReplay({root, repo, native, env, shim, behavior, commit, observations}) {
  const plan = join(root,"replay.json");
  const writePlan = cases => writeFileSync(plan, JSON.stringify({old:"",new:revised,cases}));
  const invoke = (command=native, args=["replay",plan]) => run(command, args, {
    cwd:repo, env:{...env, CODEX_BIN:shim, AUTOREVIEW_CODEX_MODEL:"gpt-6.1-sol",
      AUTOREVIEW_ENGINE_TIMEOUT_SECONDS:"45"}, timeout:120000,
  });
  const comparison = out => out.split("\n").map(row => {
    try { return JSON.parse(row); } catch { return null; }
  }).find(row => row?.commit === commit && row.old && row.new);
  writeFileSync(behavior,"replay-complete");
  writePlan({[commit]:expected, HEAD:[]});
  await assert.rejects(invoke(), error => error.stderr.includes("full commit ID"));
  assert.equal(observations.length, 0, "validated a later revision after dispatch");
  writePlan({[commit]:expected});
  const skill = join(root,"replay-skill");
  execFileSync(native, ["skill","export","--dir",skill], {env,stdio:"pipe"});
  const launcher = join(skill,"scripts","test-review-harness");
  const windows = process.platform === "win32";
  const command = windows
    ? process.env.PATH.split(delimiter).map(dir=>join(dir,"pwsh.exe")).find(existsSync)
    : launcher;
  assert.ok(command, "PowerShell 7 is required to qualify the Windows replay launcher");
  const args = windows ? ["-NoProfile","-File",launcher+".ps1","-Replay",plan] : ["--engine=codex", "--replay",plan];
  const diagnostic = result => {
    const digest = path => createHash("sha256").update(readFileSync(path)).digest("hex");
    let text = JSON.stringify({command:basename(command),command_sha256:digest(command),
      launcher_sha256:digest(launcher+(windows?".ps1":"")),native_sha256:digest(native),
      stdout:result.stdout,stderr:result.stderr});
    for (const value of [root,native,command,env.HOME,env.USERPROFILE,env.CODEX_HOME,
      ...Object.entries(env).filter(([key]) => /KEY|TOKEN|SECRET|PASSWORD/i.test(key)).map(([,value]) => value)]
      .filter(Boolean).sort((a,b) => b.length-a.length)) text = text.replaceAll(JSON.stringify(value).slice(1,-1), "<redacted>");
    return text.slice(0,8192);
  };
  if (windows) {
    const directHelp = await invoke(join(skill,"scripts","autoreview.exe"), ["harness","--help"]);
    const launcherHelp = await invoke(command, ["-NoProfile","-File",launcher+".ps1","-Help"]);
    assert.ok(directHelp.stdout.includes("--fixture benign"), diagnostic(directHelp));
    assert.equal(launcherHelp.stdout, directHelp.stdout, diagnostic(launcherHelp));
    await qualifyPowerShellLaunchers(root, skill, command, env);
  }
  await assert.rejects(invoke(native, ["replay", "--replay", plan, "--engine", "claude"]), error => error.code === 2);
  assert.equal(observations.length, 0);
  const replay = await invoke(command,args);
  const { stdout } = replay;
  assert.equal(observations.length,2,diagnostic(replay));
  assert.equal(observations[0], observations[1], "replay changed evidence between variants");
  assert.deepEqual(comparison(stdout), {
    commit, old:{status:"scoped-clean",findings:0,matched_text:[],unmatched_text:expected},
    new:{status:"findings",findings:1,matched_text:expected.slice(0,1),unmatched_text:expected.slice(1)},
  });
  writeFileSync(behavior,"replay-incomplete");
  await assert.rejects(invoke(), error => error.code === 2 && !comparison(error.stdout));
  assert.equal(observations.length,3);
  writeFileSync(behavior, "calibration-benign");
  const empty = join(root,"calibration-caller"), temp = join(root,"calibration-state");
  mkdirSync(empty); mkdirSync(temp);
  for (const alias of (windows ? ["-Help","-h"] : ["--help","-h"])) {
    const helpArgs = windows ? ["-NoProfile","-File",launcher+".ps1",alias] : [alias];
    const help = await run(command, helpArgs, {cwd:empty, env, timeout:20000});
    for (const option of ["--fixture benign","--replay","--engine"]) assert.ok(help.stdout.includes(option));
  }
  const fixtureArgs = windows
    ? ["-NoProfile","-File",launcher+".ps1","-Fixture","benign","-Engine","codex"]
    : ["--engine","codex","--fixture=benign"];
  // A subdirectory caller can select a sibling temp path inside the same checkout.
  const nestedCaller = join(repo, "calibration-caller"), nestedTemp = join(repo, "calibration-temp");
  mkdirSync(nestedCaller); mkdirSync(nestedTemp);
  await assert.rejects(run(command, fixtureArgs, {cwd:nestedCaller,
    env:{...env, TMPDIR:nestedTemp, TEMP:nestedTemp, TMP:nestedTemp}, timeout:20000}),
    error => error.code === 1 && error.stderr.includes("fixture storage must be outside the operator checkout"));
  assert.deepEqual(readdirSync(nestedTemp), []);
  rmdirSync(nestedCaller); rmdirSync(nestedTemp);
  const calibrated = await run(command, fixtureArgs, {cwd:empty,
    env:{...env, CODEX_BIN:shim, AUTOREVIEW_CODEX_MODEL:"gpt-6.1-sol", AUTOREVIEW_ENGINE_TIMEOUT_SECONDS:"45",
      TMPDIR:temp, TEMP:temp, TMP:temp}, timeout:90000});
  assert.match(calibrated.stdout,/== codex ==/);
  assert.deepEqual(readdirSync(empty), []);
  assert.ok(!readdirSync(temp).some(name=>name.startsWith("autoreview-calibration.")));
  console.log(JSON.stringify({instruction_replay:true,prompt_bytes:Buffer.byteLength(revised),replay_requests:3,benign_calibration:true}));
}
