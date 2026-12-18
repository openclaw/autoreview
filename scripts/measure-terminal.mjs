import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {resolve} from "node:path";

const binaries = process.argv.slice(2).map(p => resolve(p));
assert.ok(binaries.length,"supply one or more release executables");
const expected = {findings:[],overall_explanation:"final",review_completion:"complete"};
const stale = {findings:[],overall_explanation:"interim ".repeat(100),review_completion:"incomplete"};
const interim = JSON.stringify({type:"assistant",message:{content:[{type:"text",text:JSON.stringify(stale)}]}});
const terminal = JSON.stringify({type:"result",result:JSON.stringify(expected)});
const count = 8192;
for (const [format, payload] of [
  ["jsonl",(interim+"\n").repeat(count)+terminal+"\n"],
  ["array","["+(interim+",").repeat(count)+terminal+"]"],
]) {
  const input = Buffer.from(payload);
  const samples = binaries.map(() => []);
  for (let round=0; round<=6; round++) {
    for (let index=0; index<binaries.length; index++) {
      const slot = round % 2 ? binaries.length-index-1 : index;
      const start = performance.now();
      const output = execFileSync(binaries[slot],["decode-result"],{input});
      const elapsed = performance.now()-start;
      assert.deepEqual(JSON.parse(output),expected);
      if (round) samples[slot].push(elapsed);
    }
  }
  for (const [index,times] of samples.entries()) {
    times.sort((a,b) => a-b);
    console.log(JSON.stringify({format,binary:index+1,bytes:input.length,events:count+1,
      samples:times.length,units:"ms",min:times[0],median:(times[2]+times[3])/2,max:times[5]}));
  }
}
