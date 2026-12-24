import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

const releases = new Map([
  ["ec12a9767b33f5f1cf9172879626d1399c4b0e41ea6177a15c60980ac385ba47", "v0.9.1"],
  ["d4bb9f572407ede62c0a244ca37c4f32c0be511d04741a337e06603b9f8968cb", "v0.12.0"],
]);

export function referenceRelease(path) {
  const digest = createHash("sha256").update(readFileSync(path)).digest("hex");
  const release = releases.get(digest);
  if (!release) throw new Error("Reference helper does not match a pinned release");
  return release;
}
