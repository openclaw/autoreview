# Source in a fresh CI shell with codex_bin set to the npm package executable.
# Retain system_install until the caller finishes. The minimal Linux sandbox
# must be able to re-execute the entire trusted vendor distribution.
if [[ "$RUNNER_OS" == Linux ]]; then
  profile=/usr/share/apparmor/extra-profiles/bwrap-userns-restrict
  if ! command -v bwrap >/dev/null || [[ ! -f "$profile" ]]; then
    sudo apt-get update -qq
    sudo apt-get install -y --no-install-recommends bubblewrap apparmor-profiles
  fi
  [[ "$(bwrap --help)" == *--argv0* ]]
  sudo apparmor_parser -I /etc/apparmor.d -r "$profile"
  bwrap --unshare-user --ro-bind / / -- /usr/bin/true
  system_install=$(sudo mktemp -d /usr/local/lib/autoreview-codex-XXXXXXXX)
  sudo cp -R "$(dirname "$(dirname "$codex_bin")")/." "$system_install/"
  sudo chmod 755 "$system_install"
  codex_bin="$system_install/bin/codex"
fi
