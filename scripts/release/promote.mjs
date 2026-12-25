import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {spawnSync} from "node:child_process";
import {createReadStream,readFileSync,statSync} from "node:fs";
import {join} from "node:path";
import {Readable} from "node:stream";
import {setTimeout as delay} from "node:timers/promises";
import {verify} from "./manifest.mjs";

const [channel,dir,revision,version]=process.argv.slice(2);
const m=verify(dir,revision,version);
assert.match(m.git_tag_object,/^[a-f0-9]{40}$/);
const base="https://api.github.com/repos/"+m.repository;
const fileHash=file=>createHash("sha256").update(readFileSync(file)).digest("hex");
function exec(cmd,args) {
  const run=spawnSync(cmd,args,{stdio:"inherit"});
  if(run.error || run.status!==0) throw Error(cmd+" did not complete");
}
async function request(url,options={},allowMissing=false) {
  const response=await fetch(url,options);
  if(allowMissing && response.status===404) return null;
  if(!response.ok) throw Error("registry or release request failed with HTTP "+response.status);
  return response;
}
async function bytes(response) {
  const hash=createHash("sha256");
  for await(const chunk of Readable.fromWeb(response.body)) hash.update(chunk);
  return hash.digest("hex");
}
const ghHeaders={Accept:"application/vnd.github+json",Authorization:"Bearer "+process.env.GITHUB_TOKEN};
const github=(route,options={},missing=false)=> request(base+route,{...options,headers:{...ghHeaders,...options.headers}},missing);
async function currentTag() {
  const ref=await (await github("/git/ref/tags/"+m.tag)).json();
  assert.equal(ref.object.type,"tag");
  assert.equal(ref.object.sha,m.git_tag_object,"ref no longer identifies the signed tag");
}
async function gitRelease() {
  await currentTag();
  let release=await github("/releases/tags/"+m.tag,{},true);
  if(!release) release=await github("/releases",{method:"POST",headers:{"Content-Type":"application/json"},
    body:JSON.stringify({tag_name:m.tag,name:"Auto Review "+version,draft:true,prerelease:version.includes("-"),
      body:"Signed native Auto Review release. Verify the release manifest before installation."})});
  let state=await release.json();
  const assets=await (await github("/releases/"+state.id+"/assets?per_page=100")).json();
  const existing=new Map(assets.map(a=>[a.name,a]));
  const files=[m.crate.filename,m.npm_wrapper.filename,m.homebrew.filename,
    ...m.targets.flatMap(t=>[t.executable.filename,t.archive.filename,t.npm_platform.filename]),
    "ci-manifest.json","ci-provenance.jsonl","windows-desktop-qualification.json","release-manifest.json","release-manifest.sigstore.json"];
  for (const name of existing.keys()) assert.ok(files.includes(name),"unexpected published release asset");
  for(const name of files) {
    await currentTag();
    const file=join(dir,name), digest=fileHash(file), prior=existing.get(name);
    if(prior) {
      // A repeated keyless signing job can produce a new valid bundle for
      // identical manifest bytes. Keep and verify the original public bundle.
      if(name==="release-manifest.sigstore.json" && prior.digest!=="sha256:"+digest) {
        const response=await github("/releases/assets/"+prior.id,{headers:{Accept:"application/octet-stream"}});
        const {mkdtempSync,writeFileSync,rmSync}=await import("node:fs");
        const {tmpdir}=await import("node:os");
        const tmp=mkdtempSync(join(tmpdir(),"autoreview-signature-"));
        try {
          const bundle=join(tmp,"original.json");
          writeFileSync(bundle,new Uint8Array(await response.arrayBuffer()));
          exec("cosign",["verify-blob","--bundle",bundle,"--certificate-oidc-issuer","https://token.actions.githubusercontent.com",
            "--certificate-identity","https://github.com/"+m.repository+"/.github/workflows/release.yml@refs/tags/"+m.tag,join(dir,"release-manifest.json")]);
        } finally {rmSync(tmp,{recursive:true,force:true});}
      } else assert.equal(prior.digest,"sha256:"+digest,"immutable GitHub asset differs: "+name);
      continue;
    }
    assert.equal(state.draft,true,"refusing to add files to a published release");
    const url=new URL(state.upload_url.split("{")[0]);url.searchParams.set("name",name);
    const added=await (await request(url,{method:"POST",headers:{...ghHeaders,"Content-Type":"application/octet-stream",
      "Content-Length":String(statSync(file).size)},body:createReadStream(file),duplex:"half"})).json();
    assert.equal(added.digest,"sha256:"+digest);
  }
  await currentTag();
  if(state.draft) state=await (await github("/releases/"+state.id,{method:"PATCH",headers:{"Content-Type":"application/json"},
    body:JSON.stringify({draft:false,make_latest:version.includes("-")?"false":"legacy"})})).json();
  assert.equal(state.draft,false);
  for(const name of files) {
    const response=await request("https://github.com/"+m.repository+"/releases/download/"+m.tag+"/"+name);
    const observed=await bytes(response);
    const expected=existing.get(name)?.digest || "sha256:"+fileHash(join(dir,name));
    assert.equal("sha256:"+observed,expected,"published readback differs: "+name);
  }
}
async function registryVersion(name,crate=false) {
  const url=crate?"https://crates.io/api/v1/crates/"+name+"/"+version
    :"https://registry.npmjs.org/"+encodeURIComponent(name)+"/"+version;
  const res=await request(url,{headers:{"User-Agent":"openclaw-autoreview release verifier"}},true);
  if(!res) return null;
  const object=await res.json();
  if(crate){assert.equal(object.version.num,version);return "https://static.crates.io/crates/"+name+"/"+m.crate.filename;}
  assert.deepEqual([object.name,object.version],[name,version]);
  const tar=new URL(object.dist.tarball);assert.equal(tar.origin,"https://registry.npmjs.org");
  return tar.href;
}
async function publishOne(name,record,operation,crate=false) {
  let url=await registryVersion(name,crate);
  if(!url) {
    operation();
    for(let i=0;i<12 && !url;i++) {if(i)await delay(5000);url=await registryVersion(name,crate);}
    assert.ok(url,"published version did not become available");
  }
  assert.equal(await bytes(await request(url)),record.sha256,"immutable registry version differs: "+name);
  console.log("verified published "+name+"@"+version);
}
if(channel==="github") await gitRelease();
else if(channel==="cargo") {
  await currentTag();
  await publishOne("openclaw-autoreview",m.crate,()=>{
    exec("cargo",["package","--locked"]);
    assert.equal(fileHash(join("target/package",m.crate.filename)),m.crate.sha256,"Cargo rebuilt different package bytes");
    exec("cargo",["publish","--locked"]);
  },true);
} else if(channel==="npm") {
  await currentTag();
  const publish=(record,tag)=>exec("npm",["publish",join(dir,record.filename),"--access","public","--tag",tag,"--provenance","--registry=https://registry.npmjs.org"]);
  for(const t of m.targets) {
    await currentTag();
    await publishOne("@openclaw/autoreview-"+t.platform,t.npm_platform,()=>publish(t.npm_platform,"candidate"));
  }
  await currentTag();
  await publishOne("@openclaw/autoreview",m.npm_wrapper,()=>publish(m.npm_wrapper,"candidate"));
} else throw Error("expected github, cargo or npm channel");
