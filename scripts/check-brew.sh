#!/usr/bin/env bash
set -euo pipefail

# Exercise an isolated formula on the disposable CI runner. The production
# tap and the operator's installed command have a separate promotion step.
test "${GITHUB_ACTIONS:-}" = true
artifacts="$(cd "$1" && pwd)"
archives=("$artifacts"/autoreview-*-darwin-*.tar.gz)
test "${#archives[@]}" -eq 1
archive="${archives[0]}"
sum="$(shasum -a 256 "$archive" | cut -d' ' -f1)"
version="$("$artifacts/autoreview" --build-info | node -e 'process.stdout.write(JSON.parse(require("node:fs").readFileSync(0, "utf8")).version)')"
export HOMEBREW_NO_AUTO_UPDATE=1
brew tap-new local/autoreview-qualification
tap="$(brew --repository local/autoreview-qualification)"
mkdir -p "$tap/Formula"
cat > "$tap/Formula/autoreview-qualification.rb" <<RUBY
class AutoreviewQualification < Formula
  desc "Exercise the native Auto Review package"
  homepage "https://github.com/openclaw/autoreview"
  url "file://$archive"
  version "$version"
  sha256 "$sum"
  license "MIT"
  def install
    bin.install "autoreview" => "autoreview-qualification"
  end
end
RUBY
brew install local/autoreview-qualification/autoreview-qualification
installed="$(brew --prefix autoreview-qualification)/bin/autoreview-qualification"
expected="$(shasum -a 256 "$artifacts/autoreview" | cut -d' ' -f1)"
test "$("$installed" --version)" = "autoreview source-sha256:$expected"
