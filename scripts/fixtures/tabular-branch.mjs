import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const name = "threshold.TsV";
const oldRow = "old\té\t\\xff\t/\x1b";
const newRow = "bad\t\\xff\t\\\\xff\t/";
const normalRow = "new literal \\xff";
const before = Buffer.from("first\nsecond\n" + oldRow + "\n");
const after = Buffer.concat([
  Buffer.from("first\nsecond\nbad\t"),
  Buffer.from([255]),
  Buffer.from("\t\\xff\t/\n"),
]);

export function tabularReport(kind, input, good, bad, finding) {
  const contains = (s) => input.includes(JSON.stringify(s).slice(1, -1));
  if (kind === "tabular-deleted") {
    assert.ok(contains("-" + newRow));
    return good;
  }
  assert.ok(contains("-" + oldRow.replaceAll("\\", "\\\\")));
  assert.ok(contains("+" + newRow));
  assert.ok(contains("+" + normalRow));
  assert.ok(!contains("uncommitted-only"));
  return { ...bad, findings: [{ ...finding, code_location: { file_path: name, line: 3 } }] };
}

export async function qualifyTabular({
  repo,
  runGit,
  review,
  jsonPath,
  oracles,
  releases,
  requests,
}) {
  const table = join(repo, name),
    normal = join(repo, "ordinary.csv");
  writeFileSync(table, before);
  writeFileSync(normal, "old literal \\xff\n");
  writeFileSync(join(repo, ".gitattributes"), "*.TsV diff\n");
  runGit("add", "--", name, "ordinary.csv", ".gitattributes");
  runGit("commit", "-qm", "tabular base");
  const base = runGit("rev-parse", "HEAD").toString().trim();
  writeFileSync(table, after);
  writeFileSync(normal, normalRow + "\n");
  runGit("commit", "-qam", "tabular defect");
  const defect = runGit("rev-parse", "HEAD").toString().trim();
  writeFileSync(table, "uncommitted-only\n");
  const branch = ["--mode", "branch", "--base", base],
    escape = ["--escape-non-utf8"];
  const calls = requests();
  assert.notEqual((await review("tabular", [], false, branch)).code, 0);
  for (const mode of [
    ["--mode", "commit", "--commit", "HEAD"],
    ["--mode", "local"],
    ["--mode", "auto"],
  ]) {
    assert.notEqual((await review("tabular", escape, false, mode)).code, 0);
  }
  assert.equal(requests(), calls);
  const oracle = oracles[releases.indexOf("v0.12.0")];
  if (oracle) {
    const code = `import runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
with m['capture_storage'](Path.cwd()):
    captured=m['branch_bundle'](Path.cwd(),sys.argv[2],escape_non_utf8=True)
    sys.stdout.buffer.write(m['materialize'](captured.text).encode('utf-8'))`;
    const patch = execFileSync(
      process.env.PYTHON || (process.platform === "win32" ? "python" : "python3"),
      ["-I", "-B", "-c", code, realpathSync(oracle), base],
      { cwd: repo, encoding: "utf8" },
    );
    for (const line of ["-" + oldRow.replaceAll("\\", "\\\\"), "+" + newRow, "+" + normalRow])
      assert.ok(patch.includes(line), "released UTF-8 patch is missing " + JSON.stringify(line));
  }
  writeFileSync(join(repo, ".gitattributes"), "*.TsV -diff\n");
  const accepted = await review("tabular", [...escape, "--expect-findings"], false, branch);
  assert.equal(accepted.code, 0, accepted.diagnostic);
  assert.deepEqual(JSON.parse(readFileSync(jsonPath)).findings[0].code_location, {
    file_path: name,
    line: 3,
  });
  const previous = readFileSync(jsonPath);
  runGit("restore", "--", ".gitattributes");
  writeFileSync(table, Buffer.concat([after, Buffer.alloc(70000, 32), Buffer.from([0])]));
  runGit("commit", "-qam", "late control in invalid side");
  const beforeRejection = requests();
  const refused = await review("tabular", escape, false, branch);
  assert.notEqual(refused.code, 0);
  assert.equal(requests(), beforeRejection);
  assert.deepEqual(readFileSync(jsonPath), previous);
  rmSync(table);
  runGit("commit", "-qam", "delete tabular input");
  const deleted = await review("tabular-deleted", escape, false, [
    "--mode",
    "branch",
    "--base",
    defect,
  ]);
  assert.equal(deleted.code, 0, deleted.diagnostic);
  writeFileSync(join(repo, ".gitattributes"), "*.TsV -diff\n");
  runGit("commit", "-qam", "commit binary table attributes");
  const binaryBase = runGit("rev-parse", "HEAD").toString().trim();
  writeFileSync(table, "printable but marked binary\n");
  runGit("add", "--", name);
  runGit("commit", "-qm", "add binary table");
  writeFileSync(join(repo, ".gitattributes"), "*.TsV diff\n");
  const beforeBinary = requests();
  assert.notEqual((await review("tabular", escape, false, ["--mode", "branch", "--base", binaryBase])).code, 0);
  assert.equal(requests(), beforeBinary);
  console.log(
    JSON.stringify({
      escaped_branch: true,
      decoded_line: 3,
      deleted: true,
      committed_attributes: true,
      late_control_refused: true,
    }),
  );
}
