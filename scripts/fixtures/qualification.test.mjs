import assert from "node:assert/strict";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { finishFixture, operatorShellChunk, removeFixture, selectedCodexSkill } from "./qualification.mjs";

const body = "Read the complete installed instructions.\nThen report the finding.";
const block = (path, contents = body, name = "autoreview") =>
  `<skill>\n<name>${name}</name>\n<path>${path}</path>\n${contents}\n</skill>`;

test("Codex binds the complete body and explicit path from the same named skill", async () => {
  const root = realpathSync.native(mkdtempSync(join(tmpdir(), "autoreview-skill-identity-")));
  try {
    const install = join(root, "install"),
      other = join(root, "install-other"),
      alias = join(root, "alias");
    mkdirSync(install);
    mkdirSync(other);
    const skill = join(install, "SKILL.md"),
      wrong = join(other, "SKILL.md");
    writeFileSync(skill, body);
    writeFileSync(wrong, body);
    symlinkSync(install, alias, process.platform === "win32" ? "junction" : "dir");
    selectedCodexSkill([block(skill)], body, skill);
    selectedCodexSkill([block(join(alias, "SKILL.md"))], body, skill);
    for (const content of [
      [block(wrong)],
      [block(wrong), "Actual installation: " + skill],
      [block(skill, "partial instructions"), block(wrong, body, "another-skill")],
      [block(skill, "partial instructions"), body],
      [block(skill, body, "autoreview-other")],
      [block(skill), block(skill)],
      [block("SKILL.md")],
      [block(join(root, "missing", "SKILL.md"))],
    ])
      assert.throws(() => selectedCodexSkill(content, body, skill));
  } finally {
    await removeFixture(root);
  }
});

test("owned read-only fixture removal does not follow a directory alias", async () => {
  const root = realpathSync.native(mkdtempSync(join(tmpdir(), "autoreview-fixture-cleanup-")));
  try {
    const owned = join(root, "owned"),
      retained = join(root, "retained");
    mkdirSync(owned);
    mkdirSync(retained);
    const file = join(owned, "readonly");
    writeFileSync(file, "fixture");
    chmodSync(file, 0o444);
    writeFileSync(join(retained, "sentinel"), "retained");
    symlinkSync(retained, join(owned, "alias"), process.platform === "win32" ? "junction" : "dir");
    await removeFixture(owned);
    assert.equal(existsSync(owned), false);
    assert.equal(readFileSync(join(retained, "sentinel"), "utf8"), "retained");
  } finally {
    await removeFixture(root);
  }
});

test("all cleanup steps run sequentially and preserve the primary and each failure", async () => {
  const primary = new Error("review failed");
  const errors = ["child", "server", "root", "stageRoot"].map((name) => new Error(name));
  const visited = [];
  await assert.rejects(
    finishFixture(
      primary,
      errors.map((error) => async () => {
        visited.push("begin " + error.message);
        await Promise.resolve();
        visited.push("end " + error.message);
        throw error;
      }),
    ),
    (error) => {
      assert.ok(error instanceof AggregateError);
      assert.equal(error.cause, primary);
      assert.deepEqual(error.errors, [primary, ...errors]);
      return true;
    },
  );
  assert.deepEqual(
    visited,
    errors.flatMap((error) => ["begin " + error.message, "end " + error.message]),
  );
});

test("successful cleanup preserves the original error without replacing it", async () => {
  const primary = new Error("original review error");
  let cleaned = false;
  const operation = async () => {
    let failed;
    try {
      throw primary;
    } catch (error) {
      failed = error;
      throw error;
    } finally {
      await finishFixture(failed, [
        async () => {
          cleaned = true;
        },
      ]);
    }
  };
  await assert.rejects(operation(), (error) => error === primary);
  assert.equal(cleaned, true);
});

test("a cleanup failure prevents a positive receipt but still attempts the other root", async () => {
  const failure = new Error("root still busy");
  let stageRemoved = false,
    published = false;
  const operation = async () => {
    try {
      return { passed: true };
    } finally {
      await finishFixture(undefined, [
        async () => {
          throw failure;
        },
        async () => {
          stageRemoved = true;
        },
      ]);
    }
  };
  await assert.rejects(
    operation().then(() => {
      published = true;
    }),
    (error) => {
      assert.deepEqual(error.errors, [failure]);
      return true;
    },
  );
  assert.equal(stageRemoved, true);
  assert.equal(published, false);
});

const shellResult = (call_id, header, body) => ({
  type: "function_call_output", call_id, output: header + "\nOutput:\n" + body,
});

test("Codex shell output spans polls and an empty terminal chunk", () => {
  const progress = { tail: "", found: false, chunks: 0 };
  const history = [];
  const read = (id, header, body) => {
    history.push(shellResult(id, header, body));
    return operatorShellChunk(history, id, progress);
  };
  const running = "Process running with session ID 37";
  assert.deepEqual(read("review", running, "discou"), { session: 37, exit: null, bytes: 6 });
  assert.deepEqual(read("poll1", running, "nt.js:3\n"), { session: 37, exit: null, bytes: 8 });
  assert.deepEqual(read("poll2", "Process exited with code 0\nOriginal token count: 0", ""),
    { session: null, exit: 0, bytes: 0 });
  assert.equal(progress.found, true);
  assert.equal(progress.chunks, 3);
});

test("Codex shell proof binds the exit and body to the issued call and ignores unrelated history", () => {
  for (const code of [0, 7]) {
    const progress = { tail: "", found: false, chunks: 0 };
    const body = "Process running with session ID 40\ndiscount.js:3";
    const result = shellResult("review", "Process exited with code " + code, body);
    const other = shellResult("unrelated", "Process exited with code 1", "");
    assert.deepEqual(operatorShellChunk([result, other], "review", progress),
      { session: null, exit: code, bytes: Buffer.byteLength(body) });
    assert.equal(progress.found, true);
    assert.throws(() => operatorShellChunk([other], "review", progress), /expected one result/);
    assert.throws(() => operatorShellChunk([result, result], "review", progress), /expected one result/);
  }
});
