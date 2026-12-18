# Auto Review

This repository is building the native successor to the [Auto Review agent skill](https://github.com/openclaw/agent-skills/tree/main/skills/autoreview). For a review today, use the released agent skill. The development binary currently freezes a single regular file from a Git commit and prints its commit ID, blob ID, file mode, byte count and SHA-256. It reads the Git object even when the working copy has changed. The capture command produces no review verdict.

## Try the native capture

Install Rust and Git, then run from this checkout:

```sh
cargo test --locked
cargo run --locked -- capture --commit HEAD --path SPEC.md
cargo run --locked -- --build-info
```

Capture paths are UTF-8, literal, repository-root-relative Git paths. Symlinks, directories, missing paths and invalid revisions produce a nonzero exit. This low-level diagnostic accepts file bytes; review admission and reviewer delivery are separate milestones. The legacy `--version` probe hashes the executing binary and needs neither Git nor a configured reviewer.

See [the redesign specification](SPEC.md) for compatibility, cross-platform tests, release signing, package distribution and the separate follow-up backlog for other skills.
