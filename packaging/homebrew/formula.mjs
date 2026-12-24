import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {pathToFileURL} from "node:url";

export function formula(version, artifacts, rehearsal=false) {
  assert.match(version,/^\d+\.\d+\.\d+(?:-[a-zA-Z0-9.-]+)?$/);
  const releases=["darwin-arm64","darwin-x64","linux-arm64","linux-x64"];
  const source=(target,indent)=>{
    const archive=artifacts[target];
    assert.match(archive.sha256,/^[a-f0-9]{64}$/);
    const filename="autoreview-"+version+"-"+target+".tar.gz";
    const url=rehearsal?archive.url:"https://github.com/openclaw/autoreview/releases/download/v"+version+"/"+filename;
    if (rehearsal) assert.equal(new URL(url).protocol,"file:");
    else assert.equal(archive.filename,filename);
    return indent+"url "+JSON.stringify(url)+"\n"+indent+"sha256 "+JSON.stringify(archive.sha256);
  };
  for (const target of releases) assert.ok(artifacts[target],"missing platform "+target);
  const assets=["darwin","linux"].map(os=>"  on_"+(os==="darwin"?"macos":"linux")+" do\n"+
    "    if Hardware::CPU.arm?\n"+source(os+"-arm64","      ")+"\n"+
    "    else\n"+source(os+"-x64","      ")+"\n    end\n  end").join("\n\n");
  return `# frozen_string_literal: true

class Autoreview < Formula
  desc "Independent code review of commits, branches and local changes"
  homepage "https://github.com/openclaw/autoreview"
  version "${version}"
  license "MIT"

${assets}

  depends_on "git"

  def install
    bin.install "autoreview"
    (libexec/"skills").install "skills/autoreview"
    libexec.install "LICENSE"
  end

  def caveats
    "Skill resources: #{opt_libexec}/skills/autoreview. Register the skill in your agent configuration explicitly."
  end

  test do
    system bin/"autoreview", "skill", "verify", "--dir", libexec/"skills/autoreview"
    assert_match "--dry-run", shell_output("#{bin}/autoreview --help")
  end
end
`;
}

if (process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) {
  const [mode,version,archive,digest,target]=process.argv.slice(2);
  if (mode==="--rehearse") {
    const platforms=["darwin-arm64","darwin-x64","linux-arm64","linux-x64"];
    assert.ok(platforms.includes(target));
    const artifacts=Object.fromEntries(platforms.map(p=>[p,{url:pathToFileURL(p===target?archive:archive+".unavailable-"+p).href,
      sha256:p===target?digest:"0".repeat(64)}]));
    process.stdout.write(formula(version,artifacts,true));
  }
  else {
    assert.equal(mode,"--manifest");
    const manifest=JSON.parse(readFileSync(version));
    process.stdout.write(formula(manifest.version,Object.fromEntries(manifest.targets.map(t=>[t.platform,t.archive]))));
  }
}
