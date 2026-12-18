# Auto Review

This repository is building the native successor to the [Auto Review agent skill](https://github.com/openclaw/agent-skills/tree/main/skills/autoreview). For a review today, use the released agent skill. The development binary can freeze a regular file from a Git commit and submit a complete reviewer response to a waiting OpenClaw guest exchange on Linux or macOS. The released helper still owns review preparation and verdict publication.

## Try the native capture

Install Rust and Git, then run from this checkout:

```sh
cargo test --locked
cargo run --locked -- capture --commit HEAD --path SPEC.md
cargo run --locked -- --build-info
```

Capture paths are UTF-8, literal, repository-root-relative Git paths. Symlinks, directories, missing paths and invalid revisions produce a nonzero exit. This low-level diagnostic accepts file bytes; review admission and reviewer delivery are separate milestones. The legacy `--version` probe hashes the executing binary and needs neither Git nor a configured reviewer.

See [the redesign specification](SPEC.md) for compatibility, cross-platform tests, release signing, package distribution and the separate follow-up backlog for other skills.

## Test an OpenClaw handoff

The integration writes a response spool beside its private exchange directory, then invokes `autoreview --native-submit <exchange> <response-spool>`. The binary checks the run, pass and prompt digest, commits the complete response and removes the owned spool. On Windows the current protocol reports that POSIX directory custody is required.

To exercise a complete review with the shipped v0.9.1 helper preparing the requests and Rust submitting the responses, build the native executable and run:

```sh
cargo build --locked --release
node scripts/check-handoff.mjs /path/to/v0.9.1/skills/autoreview/scripts/autoreview target/release/autoreview
```

The test uses a synthetic Git repository and deterministic host responses. It compares prompt hashes, complete report contents, status files and exit codes with the all-Python reference, including failure on the last pass. Production submission calls only the native executable.

To measure submitter RSS and elapsed time on Linux or macOS, run `node scripts/measure-handoff.mjs target/release/autoreview`. Pass two binaries to compare them on alternating runs. The benchmark submits a 3.9 MB request's 1.97 MB response and verifies every published byte.

## Qualify distribution packages

On a development machine with Rust, Git, Node, npm and tar:

```sh
cargo build --locked --release
cargo package --locked
node scripts/qualify-packages.mjs target/release/autoreview target/distribution
```

On Windows, use `target/release/autoreview.exe`. Choose a new output directory on each run. The rehearsal packs and extracts the native archive, installs the platform-specific npm package and wrapper offline, then installs the extracted Cargo crate with its lockfile and captures a committed file with that executable. CI also exercises a temporary Homebrew formula on macOS. Successful main-branch qualification signs the development artifacts with GitHub build-provenance attestations and verifies each executable against its source commit.

`--build-info` reports the Rust target triple, executable digest and source revision. Cargo registry builds read the revision from the crate's VCS metadata. CI sets `AUTOREVIEW_BUILD_REVISION` when building a checkout. A locally built dirty crate or a checkout build without that input reports a null revision.

Use the current Python release for production reviews until the parity gates in the specification pass. Development packages are available as artifacts of qualified CI runs.
