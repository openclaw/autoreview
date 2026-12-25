import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {createHash} from "node:crypto";
import {constants, copyFileSync, cpSync, createReadStream, createWriteStream, existsSync, mkdirSync, mkdtempSync, rmSync, statSync} from "node:fs";
import {rm} from "node:fs/promises";
import {tmpdir} from "node:os";
import {basename, dirname, join, resolve} from "node:path";
import {Readable} from "node:stream";
import {pipeline} from "node:stream/promises";

// Pinned release artifacts from the first CLI line with --no-approve.
const piDigests = {
  "darwin-arm64":"7d8ea65dbbf4e1ef0f309fb17e21780c6d61e20334c66135e5513ceac230584a",
  "darwin-x64":"89d6225488c855bfeacd8f2fe8645b10defd91aeabf7f04273ee950668e8e2ef",
  "linux-arm64":"92a9fab642847f7d22bb5014b5f40a7165d7acd6e1e504e47ca14242bc4885b8",
  "linux-x64":"0c92e73a0cd8c0d4060e29dbe677071917461703edd2c0e81ea80c14c32a0daa",
  "windows-arm64":"c5374880cf32e0dc863249a1bfaefb427e3f44574cb8b1b834a4b27078bb658d",
  "windows-x64":"84d46dd580671560a11236ef659c21bd18a3f94b881731396702ca28339c27d4",
};
const claudeDigests = {
  "darwin-arm64":"vqtx3kS3r1hNLMk+N8JMG5J4kcLHIbI3t/NSIdcFQZrRVCFA6NtcxJyn/B+Sf3GxJaFJOCEfoBQXsFo10+Oj9A==",
  "darwin-x64":"yCJe1vp7juHg3xVyk0Ts8b+mcEylCo6aINg7yC7r1eI8BKfm1DT15htxl1riz3y+B1FV25emIK90d7rH+zFjLA==",
  "linux-arm64":"Q6Qh6qFmwuBG9rQFiDR6bY3XkFnwTN9AAPrnnDgBvr9sbg1Ql5wrf0lfoCDiV369EUHOzxI4i5OdHW9Vf2/oeA==",
  "linux-x64":"+m01urgelnI+VJxPaKPEK0wixgq42uZ8PeCaUk5tX/8YoDBvSmC/REVQG2jQfJAr8dxunpjJ600FvLrcj1WWTw==",
  "win32-arm64":"m/PZ8nO0Fi6FB7DpTFeHVln1useFjEEDXF1wVylxl34+Kf78s2KJVCNKozF/b/MO6jjVkewFQl+1hW5xZkaV7A==",
  "win32-x64":"g2aYBzYM5YTDio0ulAoGIGgtGRMa08WAecer4wuOUrKPwVPRfyRdmoZI01BNS8jF9yupDmQycBMuBcVui/VGNw==",
};
const input = process.argv.slice(2);
const installOnly = input[0] === "--install-only";
if (installOnly) input.shift();
const [engine, helper, native, retainBinary] = installOnly ? [input[0], null, null, input[1]] : input;
assert.ok(["claude","pi","amp"].includes(engine) &&
  (installOnly ? input.length === 2 && retainBinary : helper && native));
const windows = process.platform === "win32";
const pi = engine === "pi";
const platform = (pi && windows ? "windows" : process.platform) + "-" + process.arch;
const ampVersion = "0.0.1798113653-g2071c5";
const ampDigests = {
  "linux-x64":"KiNvrfig621NaZpDUE4I6mWo5lKAmF51Rit5ww3P3nakamvcEUp6nqIFnFW0Avw670TQtNSR5+qRCX2R1WRjfw==",
  "linux-arm64":"5isBxEnuGauT4kKk7e0d6jEx4cLGQPwSUkLk1tcslNhKKVDXNSB+ca30fr7L2R46Tm6dlS3xN8Mm/reOARXZ4A==",
  "darwin-x64":"LPUIN7Alpx56A+FgwsTXTVM4NmQNqJt9vRmrZpgubPDwl++DXfFMWPc66EYu7RUiEkut5vDueqFNI/BiMZ/m0w==",
  "darwin-arm64":"yjqCKn9LgFIyablF0ICFxNr0UsJ3olTZl37q7txFTlAwnnQb37kXCw/Al6ZWcEBnIl8IxCr0DUqTxCKLWE1SaQ==",
};
const amp = engine === "amp";
const expected = (pi ? piDigests : amp ? ampDigests : claudeDigests)[platform];
assert.ok(expected, "unsupported CLI package target");
const name = pi ? "pi-" + platform + (windows ? ".zip" : ".tar.gz") : amp ? "cli-"+platform+"-"+ampVersion+".tgz" : "claude-code-" + platform + "-2.1.296.tgz";
const url = pi ? "https://github.com/earendil-works/pi/releases/download/v0.79.0/" + name :
  amp ? "https://registry.npmjs.org/@ampcode/cli-"+platform+"/-/"+name : "https://registry.npmjs.org/@anthropic-ai/claude-code-" + platform + "/-/" + name;
const dir = mkdtempSync(join(tmpdir(),"autoreview-engine-package-"));
try {
  const archive = join(dir,name);
  const cache = process.env.AUTOREVIEW_QUALIFICATION_CACHE;
  const cached = cache && join(cache,name);
  if (cached && existsSync(cached)) {
    copyFileSync(cached,archive);
  } else {
    // Retry an idempotent GET once when the vendor connection fails. A
    // non-success HTTP response or a digest mismatch remains a hard failure.
    for (let attempt=0; ; attempt++) {
      try {
        const response = await fetch(url,{signal:AbortSignal.timeout(120000)});
        assert.ok(response.ok && response.body,"failed to fetch pinned CLI archive: "+response.status);
        await pipeline(Readable.fromWeb(response.body),createWriteStream(archive,{flags:"wx",mode:0o600}));
        break;
      } catch (error) {
        const code = error.cause?.code ?? error.code;
        if (attempt || !["UND_ERR_CONNECT_TIMEOUT","ECONNRESET","EAI_AGAIN","ETIMEDOUT","UND_ERR_SOCKET"].includes(code)) throw error;
        rmSync(archive,{force:true});
        console.error("retrying pinned CLI download after",code);
      }
    }
  }
  const digest = createHash(pi ? "sha256" : "sha512");
  for await (const part of createReadStream(archive)) digest.update(part);
  assert.equal(digest.digest(pi ? "hex" : "base64"),expected);
  if (cached && !existsSync(cached)) {
    mkdirSync(cache,{recursive:true});
    copyFileSync(archive,cached);
  }
  const tar = windows ? join(process.env.SystemRoot,"System32","tar.exe") : "tar";
  const entries = execFileSync(tar,["-tf",archive],{encoding:"utf8"}).split(/\r?\n/);
  execFileSync(tar,["-xf",archive,"-C",dir]);
  const names = entries.filter(path => path && [engine,engine+".exe"].includes(path.split("/").pop()) &&
    statSync(join(dir,path)).isFile());
  assert.equal(names.length,1,"archive must contain one engine executable");
  const binary = join(dir,names[0]);
  const version = execFileSync(binary,["--version"],{encoding:"utf8"});
  if (amp) assert.equal(version.split(" ")[0],ampVersion);
  else assert.match(version,pi ? /\b0\.79\.0\b/ : /\b2\.1\.296\b/);
  if (!installOnly) {
    const args = [resolve("scripts/check-engine.mjs"),helper,native,engine,"--bin",binary,"--fixture-provider"];
    if (amp) execFileSync(process.execPath,[resolve("scripts/check-amp-contract.mjs"),native,binary,helper],{stdio:"inherit"});
    else execFileSync(process.execPath,args,{stdio:"inherit"});
    if (engine==="claude") {
      execFileSync(process.execPath,[...args,"--stream"],{stdio:"inherit"});
      execFileSync(process.execPath,[...args,"--claude-tools","default"],{stdio:"inherit"});
      execFileSync(process.execPath,[...args,"--claude-tools","WebFetch(domain:example.invalid)"],{stdio:"inherit"});
    }
  }
  if (installOnly) {
    // Pi resolves its version, native modules and resources beside the binary.
    // Keep the vendor layout intact for a later hosted invocation.
    mkdirSync(retainBinary, {mode:0o700});
    cpSync(dirname(binary),retainBinary,{recursive:true,force:false,errorOnExist:true,verbatimSymlinks:true});
    assert.equal(execFileSync(join(retainBinary,basename(binary)),["--version"],{encoding:"utf8"}),version);
  } else if (retainBinary) copyFileSync(binary,retainBinary,constants.COPYFILE_EXCL);
} finally {
  // Every vendor child has exited. On Windows the asynchronous remover
  // handles read-only files and retries a sharing violation on this fixture.
  await rm(dir,{recursive:true,force:true,maxRetries:windows ? 5 : 0,retryDelay:150});
}
