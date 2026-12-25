import assert from "node:assert/strict";
import { existsSync, realpathSync } from "node:fs";
import { rm } from "node:fs/promises";
import { isAbsolute } from "node:path";

export function selectedCodexSkill(content, body, skillFile) {
  const selected = content
    .flatMap((text) => [...text.matchAll(/<skill>([\s\S]*?)<\/skill>/g)])
    .map((match) =>
      match[1].match(/^\s*<name>autoreview<\/name>\s*<path>([^<>\r\n]+)<\/path>([\s\S]*)$/),
    )
    .filter((match) => match && match[2].includes(body));
  assert.equal(
    selected.length,
    1,
    "Codex must bind the complete body to one autoreview skill block",
  );
  const path = selected[0][1];
  assert.ok(isAbsolute(path), "Codex selected skill path must be absolute");
  // Codex v0.179.0 canonicalizes the file path before rendering <skill>.
  // Bind that same block to the installed file, including native Windows aliases.
  assert.ok(
    realpathSync.native(path) === realpathSync.native(skillFile),
    "Codex selected another skill installation",
  );
  return selected[0][0];
}

export async function removeFixture(root) {
  await rm(root, {
    recursive: true,
    force: true,
    maxRetries: process.platform === "win32" ? 5 : 0,
    retryDelay: 150,
  });
  assert.ok(!existsSync(root), "fixture root retained");
}

export async function finishFixture(primaryError, steps) {
  const errors = [];
  for (const step of steps) {
    try {
      await step();
    } catch (error) {
      errors.push(error);
    }
  }
  if (errors.length) {
    throw new AggregateError(
      primaryError === undefined ? errors : [primaryError, ...errors],
      "fixture cleanup failed",
      { cause: primaryError },
    );
  }
}
