#!/usr/bin/env bash
set -euo pipefail

revision=${AUTOREVIEW_BUILD_REVISION:?expected the checked-out revision}
test "$revision" = "$(git --no-lazy-fetch rev-parse HEAD)"
case "$(uname -m)" in
  x86_64) platform=linux/amd64; target=x86_64-unknown-linux-gnu ;;
  aarch64) platform=linux/arm64; target=aarch64-unknown-linux-gnu ;;
  *) echo "unsupported native Linux builder architecture" >&2; exit 1 ;;
esac

# Pin the multi-architecture Rust image. Its Bookworm linker sets the ABI
# baseline while the host exercises the installed reviewers on Ubuntu.
image=rust:1.100.1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/input/source" "$work/input/.cargo" "$work/build"
git --no-lazy-fetch archive "$revision" | tar -xf - -C "$work/input/source"
(
  cd "$work/input"
  cargo +stable vendor --locked --manifest-path source/Cargo.toml vendor > .cargo/config.toml
)

# Only committed source and locked dependencies enter the build. The compiler
# gets a writable target directory and scratch, with no host Cargo credentials.
docker run --rm --platform "$platform" --read-only --network none --cap-drop ALL \
  --security-opt no-new-privileges --user "$(id -u):$(id -g)" \
  --tmpfs /tmp:rw,nosuid,nodev,mode=1777 --workdir /input/source \
  --mount "type=bind,source=$work/input,target=/input,readonly" \
  --mount "type=bind,source=$work/build,target=/build" \
  --env CARGO_HOME=/tmp/cargo --env CARGO_TARGET_DIR=/build \
  --env AUTOREVIEW_BUILD_REVISION="$revision" "$image" \
  sh -eu -c '
    toolchain="$RUSTUP_HOME/toolchains/$RUST_VERSION-$1/bin"
    test -x "$toolchain/cargo"
    export PATH="$toolchain:$PATH"
    test "$(getconf GNU_LIBC_VERSION)" = "glibc 2.36"
    getconf GNU_LIBC_VERSION
    rustc -vV
    cargo build --frozen --release
  ' build "$target"
binary="$work/build/release/autoreview"
sha=$(sha256sum "$binary" | cut -d" " -f1)
"$binary" --build-info | jq -e --arg target "$target" --arg commit "$revision" --arg sha "$sha" \
  '.target == $target and .source_revision == $commit and .executable_sha256 == $sha' >/dev/null
LC_ALL=C readelf --wide --version-info "$binary" | grep 'Name: GLIBC_'
mkdir -p target/release
install -m 0755 "$binary" target/release/autoreview
