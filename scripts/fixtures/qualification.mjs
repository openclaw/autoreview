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

// A Codex exec_command or write_stdin result contains one output chunk. A
// successful final poll may be empty even after the helper printed its finding.
export function operatorShellChunk(input, callId, progress) {
  const matching = input.filter((item) => item.type === "function_call_output" && item.call_id === callId);
  assert.equal(matching.length, 1, "expected one result for the requested Codex shell call");
  const text = matching[0].output;
  assert.equal(typeof text, "string", "Codex shell result must contain text");
  const boundary = /^Output:\r?(?:\n|$)/m.exec(text);
  assert.ok(boundary, "missing Codex shell output header");
  const header = text.slice(0, boundary.index);
  const chunk = text.slice(boundary.index + boundary[0].length);
  const session = /^Process running with session ID (\d+)\r?$/m.exec(header);
  const exit = /^Process exited with code (-?\d+)\r?$/m.exec(header);
  assert.notEqual(Boolean(session), Boolean(exit), "expected one Codex shell process state");
  const marker = "discount.js";
  const joined = progress.tail + chunk;
  progress.found ||= joined.includes(marker);
  progress.tail = joined.slice(1 - marker.length);
  progress.chunks++;
  return {
    session: session ? Number(session[1]) : null,
    exit: exit ? Number(exit[1]) : null,
    bytes: Buffer.byteLength(chunk),
  };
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
