const wrapper = "@openclaw/autoreview";
const placeholder = "0.0.0-stage";
const stable = /^[0-9]+\.[0-9]+\.[0-9]+$/;
const [phase, version] = process.argv.slice(2);
if (!stable.test(version) || (phase !== "before" && phase !== "after")) {
  throw new Error("Stable npm promotion requires a phase and a stable version.");
}

let packument;
try {
  // npm view resolves a version before exposing fields. Read the complete public
  // packument so candidate-only packages and npm's staging placeholder are visible.
  const response = await fetch("https://registry.npmjs.org/" + encodeURIComponent(wrapper), {
    headers: { Accept: "application/json", "Cache-Control": "no-cache" },
    redirect: "error",
  });
  if (!response.ok) throw new Error("npm registry read failed");
  packument = await response.json();
} catch {
  throw new Error("Cannot read public npm wrapper metadata.");
}

const tags = packument?.["dist-tags"];
const candidate = packument?.versions?.[version];
if (packument?.name !== wrapper || tags?.candidate !== version ||
    candidate?.name !== wrapper || candidate.version !== version) {
  throw new Error("Public npm candidate does not match the verified wrapper version.");
}

if (phase === "after") {
  if (tags.latest !== version) throw new Error("npm latest does not match the promoted wrapper.");
} else if (Object.hasOwn(tags, "latest")) {
  const latest = tags.latest;
  if (latest === placeholder) {
    const stagedManifest = packument.versions[placeholder];
    if (stagedManifest?.name !== wrapper || stagedManifest.version !== placeholder) {
      throw new Error("npm latest is not a verified staging placeholder.");
    }
  } else {
    if (typeof latest !== "string" || !stable.test(latest)) {
      throw new Error("npm latest is not a stable version.");
    }
    const now = latest.split(".").map(BigInt);
    const next = version.split(".").map(BigInt);
    const firstDifference = now.findIndex((part, index) => part !== next[index]);
    if (firstDifference >= 0 && now[firstDifference] > next[firstDifference]) {
      throw new Error("newer stable wrapper already selected");
    }
  }
}
