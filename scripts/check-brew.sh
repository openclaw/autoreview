#!/usr/bin/env bash
set -euo pipefail

# A disposable hosted runner is the owner of this tap and both qualifications.
test "${GITHUB_ACTIONS:-}" = true
artifacts="$(cd "$1" && pwd)"
archives=("$artifacts"/autoreview-*-darwin-*.tar.gz)
test "${#archives[@]}" -eq 1
archive="${archives[0]}"
sum="$(shasum -a 256 "$archive" | cut -d' ' -f1)"
version="$("$artifacts/autoreview" --build-info | node -e 'process.stdout.write(JSON.parse(require("node:fs").readFileSync(0, "utf8")).version)')"
platform="darwin-$(node -p process.arch)"
export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1
hold="$(mktemp -d)"
launcher=""
restore() {
  if [[ -n "$launcher" && -L "$hold/runner-brew" ]]; then
    if [[ -L "$launcher" && "$(readlink "$launcher")" == "$driver/bin/brew" ]]; then rm -- "$launcher"; fi
    if [[ -e "$launcher" || -L "$launcher" ]]; then
      echo "Intel qualification launcher changed unexpectedly" >&2
      return 1
    fi
    mv -- "$hold/runner-brew" "$launcher"
  fi
  rm -r -- "$hold"
}
trap restore EXIT
if [[ "$platform" == darwin-x64 ]]; then
  test "${RUNNER_ENVIRONMENT:-}" = github-hosted
  driver="$(cd target/qualification-homebrew && pwd)"
  snapshot="$(cd target/qualification-homebrew-core && pwd)"
  test "$(git -C "$driver" rev-parse HEAD)" = 92b5c0c1991e12f761bf6d65b696b7c21ea91890
  test "$(git -C "$snapshot" rev-parse HEAD)" = 2881ed801408e20236ebd2d883ac7eaca3769485
  launcher="$(command -v brew)"
  test "$launcher" = /usr/local/bin/brew
  test -L "$launcher"
  mv -- "$launcher" "$hold/runner-brew"
  ln -s "$driver/bin/brew" "$launcher"
  test "$(brew --prefix)" = /usr/local
  test "$(cd "$(brew --repository)" && pwd -P)" = "$(cd "$driver" && pwd -P)"
  core="$driver/Library/Taps/homebrew/homebrew-core"
  mkdir -p "$(dirname "$core")"
  test ! -e "$core"
  test ! -L "$core"
  ln -s "$snapshot" "$core"
  export HOMEBREW_NO_INSTALL_FROM_API=1
fi
test ! -e "$(brew --repository openclaw/tap)"
brew tap-new openclaw/tap
tap="$(brew --repository openclaw/tap)"
formula="$tap/Formula/autoreview.rb"
mkdir -p "$tap/Formula"
curl --fail --silent --show-error --location \
  https://raw.githubusercontent.com/openclaw/homebrew-tap/e3517f5ce520495d75e4fac7d9d9aa3becfcf10c/Formula/autoreview.rb \
  --output "$hold/published.rb"
cp "$hold/published.rb" "$formula"
brew install openclaw/tap/autoreview
installed="$(brew --prefix)/bin/autoreview"
previous="autoreview source-sha256:d4bb9f572407ede62c0a244ca37c4f32c0be511d04741a337e06603b9f8968cb"
test "$("$installed" --version)" = "$previous"
old_skill="$(brew --prefix autoreview)/libexec/skills/autoreview"
cp -R "$old_skill" "$hold/registered-skill"
node packaging/homebrew/formula.mjs --rehearse "$version" "$archive" "$sum" "$platform" > "$formula"
brew upgrade openclaw/tap/autoreview
expected="$(shasum -a 256 "$artifacts/autoreview" | cut -d' ' -f1)"
test "$("$installed" --version)" = "autoreview source-sha256:$expected"
brew test openclaw/tap/autoreview
node scripts/check-native-review.mjs --installed-smoke "$installed" "$2" "$3"
test "$(shasum -a 256 "$hold/registered-skill/scripts/autoreview" | cut -d' ' -f1)" = "${previous##*:}"
# Restore the previous public formula under its normal name, leaving operator
# skill copies outside the keg untouched across upgrade and rollback.
brew uninstall --force openclaw/tap/autoreview
cp "$hold/published.rb" "$formula"
brew install openclaw/tap/autoreview
test "$("$installed" --version)" = "$previous"
python_bin="$(brew --prefix python@3.14)/bin/python3.14"
test "$("$python_bin" "$hold/registered-skill/scripts/autoreview" --version)" = "$previous"
test "$("$python_bin" "$(brew --prefix autoreview)/libexec/skills/autoreview/scripts/autoreview" --version)" = "$previous"
