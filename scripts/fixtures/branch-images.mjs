import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const asset = (name) =>
  readFileSync(new URL("../../tests/fixtures/images/" + name, import.meta.url));
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const logo = "assets,team/logo.png";
const sides = [
  [logo, "old.png", "M", "before"],
  [logo, "new.png", "M", "after"],
  ["deleted.webp", "tile.webp", "D", "before"],
  ["photo.jpg", "photo.jpg", "A", "after"],
  ["tile.webp", "tile.webp", "A", "after"],
];

export function inspectBranchImages(kind, request, input, bad, finding) {
  const expected = sides.filter((s) => s[2] !== "D" || kind === "image-deleted");
  const images = request.input
    .flatMap((i) => (Array.isArray(i.content) ? i.content : []))
    .filter((x) => x.type === "input_image");
  assert.equal(
    images.length,
    expected.length,
    "the installed Codex CLI must deliver every attachment",
  );
  for (const [i, [path, file, change, side]] of expected.entries()) {
    const source = asset(file);
    const hash = digest(source);
    const suffix = file.split(".").pop();
    const media = suffix === "jpg" ? "jpeg" : suffix;
    const manifest = `attachment ${i + 1}: path=${JSON.stringify(path)} media_type=image/${media} bytes=${source.length} sha256=${hash} change=${change} side=${side}`;
    assert.ok(
      input.includes(JSON.stringify(manifest).slice(1, -1)),
      "missing image manifest tuple for " + path,
    );
    const match = images[i].image_url.match(/^data:image\/(png|jpeg|webp);base64,(.+)$/s);
    assert.ok(match);
    const delivered = Buffer.from(match[2], "base64");
    // The pinned CLI preserves these small single-frame formats. Compare bytes
    // so swapping equally sized before/after images fails on every OS.
    assert.equal(match[1], media);
    assert.deepEqual(delivered, source, "provider received different pixels for " + path);
  }
  return {
    ...bad,
    findings: [
      { ...finding, code_location: { file_path: logo, line: kind === "image-wrong-line" ? 2 : 1 } },
    ],
  };
}

export async function qualifyBranchImages({
  root,
  runGit,
  review,
  requests,
  jsonPath,
  oracles,
  releases,
}) {
  const repo = join(root, "image-review");
  mkdirSync(join(repo, "assets,team"), { recursive: true });
  const git = (...args) =>
    runGit("-C", repo, ...args)
      .toString()
      .trim();
  const put = (path, content) => writeFileSync(join(repo, path), content);
  git("init", "--template=", "-b", "main");
  git("config", "core.autocrlf", "false");
  put(logo, asset("old.png"));
  put("deleted.webp", asset("tile.webp"));
  git("add", "-A");
  git("commit", "-qm", "establish image base");
  const base = git("rev-parse", "HEAD"),
    branch = ["--mode", "branch", "--base", base];
  put(logo, asset("new.png"));
  rmSync(join(repo, "deleted.webp"));
  put("photo.jpg", asset("photo.jpg"));
  put("tile.webp", asset("tile.webp"));
  put(
    "changes.js",
    Array.from(
      { length: 180 },
      (_, i) => "export const changedProperty" + i + " = " + i + ";\n",
    ).join(""),
  );
  git("add", "-A");
  git("commit", "-qm", "add and modify images alongside text");
  const head = git("rev-parse", "HEAD");
  put(logo, asset("old.png"));
  const start = requests();
  const oracle = process.env.AUTOREVIEW_IMAGE_ORACLE_PYTHON;
  const compare = (deleted, rejected = false) => {
    if (!oracle) return;
    const code = `import json,runpy,sys
from pathlib import Path
m=runpy.run_path(sys.argv[1])
try:
    with m['capture_storage'](Path.cwd()):
        b=m['branch_bundle'](Path.cwd(),sys.argv[2],review_deleted_images=sys.argv[3]=='yes')
        print(json.dumps([[i.path,i.sha256,i.change,i.side] for i in b.images]))
except SystemExit as e:
    print(json.dumps({'refusal':str(e)}))`;
    const result = JSON.parse(
      execFileSync(
        oracle,
        [
          "-I",
          "-B",
          "-c",
          code,
          realpathSync(oracles[releases.indexOf("v0.12.0")]),
          base,
          deleted ? "yes" : "no",
        ],
        { cwd: repo, encoding: "utf8" },
      ),
    );
    if (rejected) assert.ok(result.refusal, "released image oracle accepted the invalid fixture");
    else
      assert.deepEqual(
        result,
        sides
          .filter((s) => s[2] !== "D" || deleted)
          .map(([path, file, change, side]) => [path, digest(asset(file)), change, side]),
      );
  };
  compare(false);
  compare(true);
  let run = await review(
    "image-default",
    ["--expect-findings", "--max-prompt-bytes", "6200"],
    false,
    branch,
    repo,
  );
  assert.equal(run.code, 0, run.diagnostic);
  assert.ok(
    requests() - start >= 2,
    "every required pass must receive the image manifest and attachments",
  );
  assert.deepEqual(JSON.parse(readFileSync(jsonPath)).findings[0].code_location, {
    file_path: logo,
    line: 1,
  });
  run = await review(
    "image-deleted",
    ["--review-deleted-images", "--expect-findings"],
    false,
    branch,
    repo,
  );
  assert.equal(run.code, 0, run.diagnostic);
  run = await review("image-wrong-line", [], false, branch, repo);
  assert.equal(run.code, 2, run.diagnostic);
  const prior = readFileSync(jsonPath);
  const before = requests();
  run = await review("image-default", ["--engine", "pi"], false, branch, repo);
  assert.notEqual(run.code, 0);
  assert.match(run.diagnostic, /image review requires the Codex engine/);
  for (const [path, bytes] of [
    ["bad.png", asset("new.png").subarray(0, -8)],
    ["bad.webp", asset("animated.webp")],
    ["bad.png", asset("photo.jpg")],
    ["bad.jpg", asset("stereo.jpg")],
  ]) {
    git("reset", "--hard", head);
    put(path, bytes);
    git("add", "--", path);
    git("commit", "-qm", "exercise unsupported image");
    compare(false, true);
    run = await review("image-default", [], false, branch, repo);
    assert.notEqual(run.code, 0, run.diagnostic);
  }
  assert.equal(requests(), before);
  assert.deepEqual(readFileSync(jsonPath), prior);
  console.log(
    JSON.stringify({
      image_review: true,
      formats: ["png", "jpeg", "webp"],
      default_deleted_pixels: false,
      optional_deleted_pixels: true,
      all_passes: true,
      exact_provider_bytes: true,
      released_image_oracle: Boolean(oracle),
    }),
  );
}
