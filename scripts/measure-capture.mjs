import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {createHash} from "node:crypto";
import {closeSync, mkdtempSync, openSync, rmSync, writeSync} from "node:fs";
import {tmpdir} from "node:os";
import {join, resolve} from "node:path";

const binaries = process.argv.slice(2).map(p => resolve(p));
assert.ok(binaries.length, "supply one or more release executables");
const repo = mkdtempSync(join(tmpdir(), "autoreview-capture-"));
try {
  const git = (...args) => execFileSync("git", ["-c","user.name=Fixture","-c","user.email=fixture@example.invalid",
    "-c","core.autocrlf=false","-c","core.compression=1","-c","commit.gpgSign=false",...args], {cwd:repo, encoding:"utf8"}).trim();
  git("init","--quiet","--template=");
  const block = Buffer.alloc(1024 * 1024, 0x2a);
  const digest = createHash("sha256");
  const file = openSync(join(repo,"candidate.bin"),"wx");
  try {
    for (let i = 0; i < 128; i++) {
      let offset = 0;
      while (offset < block.length) offset += writeSync(file,block,offset,block.length-offset);
      digest.update(block);
    }
  } finally {closeSync(file);}
  git("add","--","candidate.bin"); git("commit","-qm","fixture");
  const expected = {commit:git("rev-parse","HEAD"),blob:git("rev-parse","HEAD:candidate.bin"),
    bytes:block.length * 128, mode:"100644", path:"candidate.bin", sha256:digest.digest("hex")};
  const samples = binaries.map(() => []);
  for (let round = 0; round <= 6; round++) {
    for (let index = 0; index < binaries.length; index++) {
      const slot = round % 2 ? binaries.length - index - 1 : index;
      const start = performance.now();
      const stdout = execFileSync(binaries[slot],["capture","--commit",expected.commit,"--path",expected.path],{cwd:repo});
      const ms = performance.now() - start;
      assert.deepEqual(JSON.parse(stdout),expected);
      if (round) samples[slot].push(ms);
    }
  }
  for (const [index, times] of samples.entries()) {
    times.sort((a,b) => a-b);
    console.log(JSON.stringify({binary:index+1,bytes:expected.bytes,units:"ms",samples:times.length,
      min:times[0],median:(times[2]+times[3])/2,max:times[5]}));
  }
} finally {rmSync(repo,{recursive:true,force:true});}
