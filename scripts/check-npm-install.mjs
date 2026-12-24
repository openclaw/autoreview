import assert from "node:assert/strict";
import {spawn} from "node:child_process";
import {createHash} from "node:crypto";
import {createReadStream, mkdirSync, readFileSync, writeFileSync} from "node:fs";
import {createServer} from "node:http";
import {basename, dirname, join} from "node:path";

export async function installWrapper({consumer,cache,wrapper,platform,artifacts,runDir}) {
  const name = wrapper.name, arch = platform.name;
  const tara = new Map([[name,artifacts.wrapper],[arch,artifacts.platform]]);
  const integrity = new Map([...tara].map(([n,file]) => [n,"sha512-"+createHash("sha512").update(readFileSync(file)).digest("base64")]));
  const downloaded = new Set();
  const server = createServer((req,res)=>{
    try {
      const route = decodeURIComponent(new URL(req.url,"http://localhost").pathname.slice(1));
      if (route.startsWith("tar/")) {
        const key=route.slice(4);
        if (!tara.has(key)) {res.writeHead(404).end(); return;}
        downloaded.add(key);
        res.writeHead(200,{"Content-Type":"application/octet-stream"});
        createReadStream(tara.get(key)).pipe(res);
        return;
      }
      let pkg;
      if (route===name) pkg=wrapper;
      else if (route===arch) pkg=platform;
      else if (Object.hasOwn(wrapper.optionalDependencies,route)) {
        const [os,cpu]=route.slice((name+"-").length).split("-");
        pkg={...platform,name:route,os:[os],cpu:[cpu]};
        if(os!=="linux") delete pkg.libc;
      } else {res.writeHead(404).end();return}
      const version=pkg.version;
      const base="http://127.0.0.1:"+server.address().port;
      res.writeHead(200,{"Content-Type":"application/json"}).end(JSON.stringify({name:route,
        "dist-tags":{latest:version},versions:{[version]:{...pkg,dist:{
          tarball:base+"/tar/"+encodeURIComponent(route),integrity:integrity.get(route)}}}}));
    } catch {res.writeHead(500).end();}
  });
  await new Promise((resolve,reject)=>{server.once("error",reject);server.listen(0,"127.0.0.1",resolve)});
  const url="http://127.0.0.1:"+server.address().port+"/";
  mkdirSync(consumer,{recursive:true});
  writeFileSync(join(consumer,"package.json"),JSON.stringify({name:"offline-consumer",version:"0.0.0",private:true}));
  writeFileSync(join(consumer,".npmrc"),"registry="+url+"\n@openclaw:registry="+url+"\n");
  const invocation=(args,cwd=consumer,offline=false)=>{
    const win=process.platform==="win32";
    const cmd=win?process.execPath:"npm";
    const argv=win?[join(dirname(process.execPath),"node_modules/npm/bin/npm-cli.js"),...args]:args;
    return new Promise((resolve,reject)=>{
      const proc=spawn(cmd,argv,{cwd,env:{...process.env,npm_config_cache:cache,npm_config_registry:url,
        npm_config_userconfig:join(consumer,".npmrc"),npm_config_offline:String(offline),npm_config_update_notifier:"false"},
        stdio:["ignore","pipe","pipe"]});
      let stdout="",stderr="";
      proc.stdout.on("data",v=>{stdout+=v;});proc.stderr.on("data",v=>{stderr=(stderr+v).slice(-1500);});
      proc.once("error",reject);proc.once("close",code=>code===0?resolve(stdout.trim()):reject(Error("npm exited "+code+": "+stderr)));
    });
  };
  try {
    await invocation(["install","--no-audit","--no-fund","--ignore-scripts",name+"@"+wrapper.version]);
    assert.deepEqual([...downloaded].sort(),[arch,name].sort());
  } finally {
    server.closeAllConnections();
    await new Promise(yes=>server.close(yes));
  }
  // No registry is listening now. Enter through the user-facing npm command.
  const info=JSON.parse(await invocation(["exec","--offline","--","autoreview","--build-info"],consumer,true));
  assert.equal(info.executable_sha256,artifacts.digest);
  const skillDir=join(runDir,"npm installed skill");
  await invocation(["exec","--offline","--","autoreview","skill","export","--dir",skillDir],consumer,true);
  const selection=JSON.parse(await invocation(["exec","--offline","--","autoreview","skill","verify","--dir",skillDir],consumer,true));
  assert.equal(selection.build.executable_sha256,artifacts.digest);
  return join(consumer,"node_modules",...name.split("/"),basename(wrapper.bin.autoreview));
}
