# Auto Review

This repository is building the native successor to the [Auto Review agent skill](https://github.com/openclaw/agent-skills/tree/main/skills/autoreview). For a review today, use the released agent skill. The development binary verifies committed file identities, decodes terminal reviewer responses, checks Amp execution streams and OpenClaw model identity, and prepares and submits POSIX guest reviews. For Codex, Pi, Claude Code, and the POSIX Amp and direct OpenClaw routes, the development binary owns capture, reviewer launch and verdict publication.

## Install the matching development skill

Select the native binary from your chosen installation and export into a fresh absolute directory outside the repository under review:

```sh
autoreview skill export --dir "$HOME/.agents/skills/autoreview-native"
autoreview skill verify --dir "$HOME/.agents/skills/autoreview-native"
```

On Windows, a standalone Codex profile can select the exported skill under its own `$env:CODEX_HOME\skills\autoreview`. Codex 0.179.0 also looks in the actual Windows user profile for `.agents\skills`. Changing `HOME` or `USERPROFILE` does not redirect that known folder. [Codex skill discovery](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/ext/skills/src/host_roots.rs#L150-L166)

An export copies the executable, instructions, PowerShell entry point and build receipt together. Pass `--symlink` to register a directory link to a verified build under the sibling `.autoreview-versions` store. Keep that version while any selection points to it. Reinstalling Cargo or Brew leaves this skill bound to its original build. Verify using an independently selected binary from the same build. For an upgrade, export to a new versioned directory, verify it, then select it in the agent's skill configuration. Keep the prior directory selected until the new one verifies. Roll back by selecting the previous directory.

For the OpenClaw plugin, install the guest build under the managed skill name `autoreview`. On a host with a different architecture, unpack the archive built for the guest and install its complete `skills/autoreview` directory in a protected skill root. The agent uses the Gateway-bound `autoreview` tool. The sandbox needs Git and the native executable for its own platform. [OpenClaw plugin setup](https://docs.openclaw.ai/tools/autoreview)

## Run a native Codex review

From a working tree, run the development binary with an installed Codex CLI and an explicitly configured `CODEX_API_KEY`. To review the current commit and get machine-readable output, choose report paths outside the checkout.

```sh
autoreview --mode commit --commit HEAD --engine codex --max-priority P2 \
  --json-output ../review.json --status-output ../review-status.json
```

Commit review verifies the Git blobs for regular UTF-8 text, including root commits. Ordinary committed text sends Git hunks. When every path can be disclosed, the reviewer also receives the commit message and diffstat. A binary deletion sends the previous mode and object ID. Commit and branch reviews also recognize a binary deletion if attributes force a text diff. Changes to working-tree attributes cannot hide committed text hunks. Sensitive tracked text and sensitive untracked files are omitted before inference. A changed sensitive binary stops the review. Binary additions and modifications outside the documented projections, merges and missing history stop capture. `--dry-run` checks capture and Codex startup. Add `--codex-bin` to select an installed executable.

For a committed branch, run `autoreview --mode branch --base origin/main --engine codex`. Without an explicit base, the runner reads the current PR base through the installed GitHub CLI and uses `origin/main` when no PR base is available. It compares the merge base with HEAD. Omit `--mode` to review local changes first, then a clean feature branch. A clean main checkout reports that it has no review target. To review the index and working tree, run `autoreview --mode local --engine codex` (`uncommitted` is an alias). An optional local `--base REV` replaces HEAD as the staged comparison. Untracked regular text files are included. On a path changed in both layers, each finding must identify the exact frozen source and excerpt. An index finding is labeled `INDEX-only` even when the working copy fixes it.

A staged or unstaged binary deletion sends its Git metadata. Re-adding a text file at the same path after staging the deletion retains the separate working-copy identity. Binary additions and modifications require another review route.

Local capture accepts an unborn branch and a normal index. Before the first commit, a staged file is an addition, even if the working file already contains a correction. Switching the unborn branch or creating its first commit during review invalidates the result. Unused Git filters are allowed. When Git needs a clean or process filter to read a working file, local review stops before inference. Use branch or commit mode to review its committed bytes. Split indexes are supported in primary and linked worktrees. A missing or mismatched shared index stops capture. Cone and pattern-based sparse checkouts use the current worktree’s rules. A manually skipped path inside those rules stops capture. Local reviews honor Git hunk settings, driver binary classification and hunk-header patterns. The private diff uses repository-local attribute overrides and can read ordinary rules files inside the checkout selected by `core.attributesFile` or `diff.orderFile`. A missing or unreadable attributes file suppresses the default user attributes. Git requires the order file when a tracked diff has entries. The reviewer sees staged patches in their configured order, followed by unstaged patches and untracked files. External rule files, external diff commands and text conversion are outside this route. The runner prepares a private index for Git diffs and verifies the candidate again before dispatch and report publication.

Set `--max-prompt-bytes` to control how many UTF-8 bytes Codex receives per pass (default 512,000). Rust packs complete files together. For oversized committed files it reviews Git’s unified diff, keeping both sides of a change together when the hunk fits. Larger fragments carry file and line coordinates. For a mixed local path each owning pass receives the index and working snapshots and the genuinely removed lines. That attribution context must fit alongside its fragment. Set `--max-review-passes` or `AUTOREVIEW_MAX_REVIEW_PASSES` to cap the number of calls. Commit and branch reviews stream admitted source and unified diffs into private temporary files. Local capture has a 64 MiB evidence limit. All three modes allow up to 4 MiB per prompt and 4,096 passes. It checks the entire plan before starting Codex.

For a changed submodule pin, the review includes the old and new commit IDs and their URLs from the selected versions of `.gitmodules`. Findings about a pin use line 1 of its superproject path. Local review requires clean dependency contents. Commit the nested changes first, or select a committed branch or commit. Auto Review reads the parent’s pins without fetching or checking out the dependency.

If a required pass fails, the previous report stays on disk and the current status records failure. If Codex returns a valid incomplete assessment, the report contains the findings and provider conclusions from all passes and the command exits 2.

The native runner uses a private workspace and the model selected by `--model` or `AUTOREVIEW_CODEX_MODEL`. Codex can use `CODEX_API_KEY` or an external file login from `CODEX_HOME` (the default is the operator’s `.codex` directory). It links only `auth.json` into the isolated credential store so Codex can persist a refresh. An explicit API key still honors the saved account’s workspace policy. File login requires symlink support. To select a command-authenticated Responses provider, use `--codex-config model_provider=NAME` with the same provider selected in your external Codex configuration. Auto Review freezes the endpoint, catalogue and configured stream idle timeout before launching Codex. The absolute attempt limit is controlled by `--engine-timeout-seconds`. On POSIX, `--codex-route API_HOSTNAME` selects the unique matching endpoint in an external operator-owned configuration. It accepts either that provider’s command authentication or its private bearer credential. Use exactly one selector. The `keyring`, `auto` and `ephemeral` stores bind execution to the operator’s Codex home. Current `codex exec` reloads personal instructions there on each request. Auto Review stops before inference with `profile_instruction_isolation_unavailable` on these routes. File-backed sessions retain their configured logged-out fallback. Other stores require an explicitly selected provider to use that route. Capability probes, the reviewer workspace, logs and SQLite state stay private to the invocation. It checks the commit, index and working tree before dispatch and again before publication. Read the status for each invocation. A failure can leave a previous JSON report on disk. Concurrent writers to either destination are refused. Each writer holds an exclusive sibling lock until its output is complete. A later invocation can reuse a lock left by a forcibly terminated writer. Exit 0 indicates a clean or qualifying result, exit 1 indicates findings, an incorrect verdict or failure, and exit 2 indicates an incomplete review. `--expect-findings` makes an accepted finding the success condition.

Codex defaults to `gpt-6.2-sol`. If the CLI reports that the account cannot access that model, the runner verifies the source again and retries once with `gpt-6.1-sol`. When a matching command-authenticated provider is configured, confirmed logout selects that provider directly. A qualifying subscription authentication or model refusal can instead retry the same model once on the configured provider. Use `--codex-no-fallback` to pin the selection. Permanent authentication errors stop the attempt immediately. Three recoverable authentication errors within a minute also stop it. Status includes observed usage from failed attempts.

Select a service tier with `--codex-speed fast|ultrafast|flex|default` or `AUTOREVIEW_CODEX_SPEED`. Repeat `--codex-config key=value` for model and response tuning, or set `AUTOREVIEW_CODEX_CONFIG` to a semicolon-separated list. CLI config replaces the environment list. Explicit speed overrides raw `service_tier`. Otherwise the raw tier wins, defaulting to ultrafast. Codex applies each model’s supported tiers.

Use `--stream-engine-output` to see Codex start its turn, deliver messages and report usage while it runs. Tool events and raw diagnostics produce activity counts. For a local diagnostic of the first attempt on Linux or macOS, also pass `--engine-stage-dir` with an absolute path to an existing private directory (mode `0700`) outside the checkout. Auto Review writes `engine-stage.json` at review exit if the destination is eligible and unused. It contains observed stage flags and the terminal state. Use the review status for the verdict. Windows supports streaming and omits the POSIX diagnostic file.

Use `--prompt` for additional instructions and `--prompt-file instructions.md` for instructions kept in the checkout. For literal instructions that begin with a flag, use the attached form, such as `--prompt=--example`. Run `autoreview --help` for the available reviewer controls. Repeat either option as needed. Use `--dataset metrics.csv` for supplementary UTF-8 evidence. The reviewer receives literal instructions first, followed by prompt files in argument order. Larger datasets split into labeled byte ranges. Every evidence batch covers the complete change. A dataset grants no additional finding locations. For branch or commit reviews, use `--source-context PATH` for partitionable committed evidence or `--source-context-file PATH` to keep it intact on every pass. Both forms send the reviewed Git blob even if the checkout contains different text. Each pass verifies the blob and checks the checkout for changes. Findings remain scoped to the changes under review. If an evidence file changes during review, the prior report is preserved.

Use `--output ../review.txt` to archive the human-readable verdict printed to stdout. Use `--require-finding TEXT` more than once to require multiple accepted findings or phrases. A missing phrase makes the review incomplete and returns exit 2, including when `--expect-findings` is set.

For an advisory on a clean committed branch, add `--preflight-output ../preflight.md --preflight-repo OWNER/REPO`. The block records the reviewed merge base and head, the executable identity, completion and finding counts. A dirty branch clears the stale advisory and refuses export.

Branch reviews can compare committed `.sql.gz` and `.json.gz` archives. Each side must contain one gzip member that decodes to UTF-8 text. Findings refer to the archive path and the line in the decoded text. Each affected pass carries the before and after Git object IDs, byte counts and content digests. Modified working-copy archives stay outside the branch comparison.

For changes to PNG, JPEG or WebP files, use branch mode with Codex. Added images attach the HEAD version. Modified images attach both committed versions. Deleted images send metadata by default. Add `--review-deleted-images` to review the former pixels. Use line 1 for image findings. Every pass receives the same attachment set. Each encoded image must fit within 20 MiB and the set within 100 MiB.

For a branch containing legacy CSV or TSV text, use `--escape-non-utf8`. The review shows each invalid byte as `\xNN` and doubles literal backslashes in that file’s hunks. Findings use the original path and line. Binary additions and modifications are refused. A binary deletion carries its committed identity.

For a regular-text branch, a successful `--dry-run` prints the merge base, head and SHA-256 of the released branch bundle. Preserve the base argument's original spelling when preparing an assignment manifest. Pass a v1 allocation manifest with `--review-batches .review/batches.json`. Each assignment names its changed files, committed context files and obligations. All original changes and declared contexts must appear in at least one assignment. Multiple assignments require an integration assignment. Every assignment must fit one prompt. A finding outside that assignment makes the review incomplete. The JSON report includes the frozen unit offsets, digests and per-assignment completion. Use the same manifest with `--dry-run` to check the complete plan before inference. [Release-compatible manifest example](https://github.com/openclaw/agent-skills/blob/f81a09ec6fc064dbdd8e3fd0da4f95efd0578857/skills/autoreview/tests/test_review_batches.py#L418-L433)

## Compare review instructions

From the reviewed repository, run `autoreview replay cases.json`. Use full commit IDs available locally. The plan accepts an empty stock prompt and an ordered set of cases. Replace the example ID with a commit from your repository.

```json
{
  "old": "",
  "new": "Check the inclusive boundary.",
  "cases": {
    "0123456789abcdef0123456789abcdef01234567": ["threshold"]
  }
}
```

Each case runs both prompts through Codex on the same commit at P0–P3 with one pass per prompt. Both reviews use the configured model with fallback and web search disabled. After both complete, the command prints a JSON comparison containing the finding counts and matched and unmatched substrings. Scoring ignores case and keeps expected text out of the reviewer prompts. An incomplete review stops the run before it scores the pair.

For an exported skill, use `scripts/test-review-harness --replay cases.json` on POSIX or `scripts/test-review-harness.ps1 -Replay cases.json` in PowerShell. Replace the v0.12.0 Python replay command with either launcher or the native command above. The default three-defect calibration remains in the v0.12.0 skill.

To check false positives against the released, safe `app.js` change, run `autoreview harness --fixture benign`. It runs Codex and Claude in order against a temporary repository. Select individual reviewers with repeatable `--engine` options. The exported launchers accept `--fixture benign` or PowerShell `-Fixture benign`. Each reviewer must complete cleanly. Auto Review removes the fixture when the run ends.

## Run Pi or Claude Code

Use `--engine pi` with Pi 0.79.0 or newer, or `--engine claude` with Claude Code 2.1.169 or newer. Claude Fable requires 2.1.170. Select the binary with `--pi-bin` or `--claude-bin`. Both use the same native commit, branch and local capture and report paths as Codex.

Pi reads the selected external profile, receives the prompt on stdin and runs with tools and project customization disabled. Claude runs in safe mode, uses its selected external profile and accepts `--no-tools`, `--no-web-search`, `--claude-allowed-tools` and `--stream-engine-output`. WebFetch requires a named domain. Streaming prints event progress while the CLI runs. Use `--model` and `--thinking` to override the selected reviewer defaults.

## Run an Amp review on Linux or macOS

Use `--engine amp` with a trusted Amp CLI and an explicit `AMP_API_KEY`. Select a provider-qualified model with `--model` and an effort with `--thinking`. Use `--amp-bin` to select a specific installation. Before sending the change, Auto Review checks the CLI options, verifies that the private runtime rejects an MCP probe, and checks that only its generated review plugin is active. Native Windows requires running this route in WSL. To qualify an enrolled account, run `node scripts/check-hosted-review.mjs <autoreview> amp <amp-cli> <provider/model>` with its `AMP_API_KEY`. The fixture expects a finding at line 3 of a synthetic commit. Hosted Amp inference still requires qualification.

## Run a direct OpenClaw review

Use an installed OpenClaw CLI with restricted `agent exec` support on Linux or macOS. From the repository under review, run:

```sh
autoreview --engine openclaw --mode commit --commit HEAD --model openai/gpt-6.1-sol
```

OpenClaw selects the active external config. Supply an absolute `--openclaw-config` to select another one. The reviewer receives evidence on stdin in an empty working directory. Auto Review reads the vendor's effective tool and agent sections, disables tool grants, skills and injected context, and checks the terminal provider and model. The status records the models that actually responded. Changes to the selected config file or its JSON5 includes invalidate the review. Use `--dry-run` to check the config and installed CLI without contacting the provider. Windows retains the released POSIX-only refusal for this route.

## Try the native capture

Install Rust and Git, then run from this checkout:

```sh
cargo test --locked
cargo run --locked -- capture --commit HEAD --path SPEC.md
cargo run --locked -- --build-info
```

Capture paths are UTF-8, literal, repository-root-relative Git paths. Symlinks, directories, missing paths and invalid revisions produce a nonzero exit. This low-level diagnostic accepts file bytes; review admission and reviewer delivery are separate milestones. The legacy `--version` probe hashes the executing binary and needs neither Git nor a configured reviewer.

See [the redesign specification](SPEC.md) for compatibility, cross-platform tests, release signing, package distribution and the separate follow-up backlog for other skills.

The capture diagnostic computes content SHA-256 and verifies the Git blob ID during one read from Git. To compare release executables on the same 128 MiB fixture, run `node scripts/measure-capture.mjs <first-binary> <second-binary>`. Each measurement checks the complete manifest.

## Qualify a reviewer

Build with `cargo build --locked --release`. Pass the shipped v0.9.1 helper and the Rust executable to the qualification driver. For example:

```sh
node scripts/check-engine.mjs /path/to/v0.9.1/skills/autoreview/scripts/autoreview target/release/autoreview codex
node scripts/check-engine.mjs /path/to/v0.9.1/skills/autoreview/scripts/autoreview target/release/autoreview pi --fixture-provider
```

The driver commits an inclusive discount threshold, introduces an off-by-one regression and requires a finding at the changed line. It invokes the selected installed CLI through the reference's isolation policy, passes its terminal response to Rust and compares the result before the reference publishes a verdict. Use `--bin <absolute-path>` to select a particular CLI. A configured run uses the operator's existing provider route. Amp requires a qualified POSIX install and an enrolled API key.

Codex, Claude, Pi and direct OpenClaw can use `--fixture-provider` to send synthetic evidence to a temporary loopback endpoint with isolated test configuration. The endpoint checks the changed bytes and the synthetic credential. Codex uses its named HTTPS provider and command authentication with an ephemeral CA. The fixture requires OpenSSL and rustc. The other transports also check the advertised tool inventory. Claude also supports `--stream` to exercise JSONL. These runs qualify real CLI transport with deterministic responses. Hosted model qualification uses the configured route separately. In CI, the Pi and Claude package tests verify pinned archive digests before executing the vendor binaries. The OpenClaw fixture installs version 2026.12.15, reads its isolated configuration through the CLI and runs a restricted agent against the same regression.

For release qualification, run the [hosted reviewer workflow](.github/workflows/hosted-review.yml) on main. Choose a successful native CI run, its runner and an engine. Selecting `all` exercises the supported engines on one machine. The workflow verifies the archive attestation, runs the installed vendor CLIs against a real provider, and records the model, OS, architecture, executable digest, revision, timing and finding.

Restrict the `hosted-review` environment to main. Enroll `AUTOREVIEW_HOSTED_OPENAI_API_KEY` for Codex, Pi and OpenClaw, `AUTOREVIEW_HOSTED_ANTHROPIC_API_KEY` for Claude, and `AUTOREVIEW_HOSTED_AMP_API_KEY` plus an enrolled `AMP_MODEL` for Amp. Each review step receives its selected provider credential. Direct OpenClaw and Amp use POSIX runners. On Windows, select Codex, Pi or Claude.


`decode-result` reads the terminal payload selected by the adapter. Codex selects its final-message file, Pi supplies printed output, and Claude can supply JSON, a JSON array or JSONL. A malformed final result supersedes earlier messages. Amp's private result file is eligible only after independent stream, process and file checks. `check-amp-stream` verifies the single adapter invocation and returns its success boolean. `openclaw-completion` checks the bounded terminal envelope and optional selected model and returns its final text and effective model. None of these diagnostic commands publishes a review verdict.

On Windows the v0.9.1 parser refuses both OpenClaw routes before launching a child. The fixture checks this refusal, sends a synthetic Git diff through the published Windows OpenClaw package using a disposable config, and validates its terminal model and finding in Rust. A Windows operator review still needs native private-directory and process ownership. On Linux the Codex test requires a working read-only sandbox. The CI job tests Bubblewrap startup and uses the distribution's AppArmor profile.

On a qualified POSIX Amp runtime, pass the observed child exit code and its isolated directory to `amp-completion --runtime-dir <directory> --exit-code <code>`. Supply the outer stream on stdin after the child exits. The command verifies the adapter invocation, checks for a private generation error, opens the owned result file and returns its bounded UTF-8 text. A nonzero exit, shared file, linked file or mismatched stream produces no report.

`openclaw-policy` reads one JSON object with the operator's validated `agents` and `tools` sections. It produces the sparse `agent exec --config-override` used for review. It clears ambient skills, tool grants, runtime consent on named agents and model fallbacks while retaining the selected primary. The host reads these sections through the configured OpenClaw CLI before starting a review.

## Test an OpenClaw handoff

On Linux or macOS, `autoreview --engine openclaw --native-handoff <fresh-exchange>` prepares all requests, validates pass results and publishes the report without a local reviewer CLI. Place the exchange below an owned private directory outside the checkout. The host owns model admission and inference. The compatible file transport writes a response spool beside the exchange and invokes `autoreview --native-submit <exchange> <response-spool>`. The binary checks the run, pass and prompt digest, commits the complete response and removes the owned spool. On Windows the current protocol reports that POSIX directory custody is required.

A sandbox plugin can use `autoreview guest verify <skill-directory>` to verify the installed skill and read its supported exchange protocol. The sandbox integration can start `autoreview guest run <fresh-directory> [review-options]`, read `autoreview guest request <directory> <pass>` and send its admitted response on stdin to `autoreview guest respond <directory> <pass>`. The owning command returns one bounded JSON object containing the exit code, report and status. It removes its private operation directory on completion.

To test the native and released implementations together, build the development executable and run:

```sh
cargo build --locked --release
node scripts/check-handoff.mjs /path/to/v0.9.1/skills/autoreview/scripts/autoreview target/release/autoreview
```

The fixture tests all four combinations of request producer and response submitter. It compares the reports, status and exit codes with the tagged helper, verifies each producer’s prompt digests, and exercises failure on the last pass. Run `node scripts/check-guest-cli.mjs target/release/autoreview` to test the three sandbox commands with Python absent, including automatic branch selection, effective model binding and cancellation.

To measure submitter RSS and elapsed time on Linux or macOS, run `node scripts/measure-handoff.mjs target/release/autoreview`. Pass two binaries to compare them on alternating runs. The benchmark submits a 3.9 MB request's 1.97 MB response and verifies every published byte.

### Qualify the installed plugin with a Linux guest

Run `node scripts/check-plugin-guest.mjs <npm-install> <OpenClaw tool.ts> <Linux-skill> <incompatible-skill> <released-Python-skill> <local-Debian-SCM-image>` on a Docker host. The npm installation supplies the OpenClaw CLI and SDK. Use the plugin source under `extensions/autoreview/src` in its owning checkout, a verified Linux x64 or ARM64 skill archive, and a read-only incompatible skill such as a macOS binary. Use a local image with the same architecture as the Linux skill. It needs Git, POSIX utilities and system Python for the legacy check. The native guest PATH contains only Git.

The fixture commits the regression inside the disposable guest, exercises both skill transports through the plugin, and requires the installed host CLI to deliver the changed line to an isolated loopback provider. It exercises upgrade and rollback from the packaged plugin and Python skill, model denial, revocation before stdin delivery and guest cleanup. Pass `--previous-native <pre-protocol-Linux-skill>` to prove an older executable with a valid receipt is refused before admission. Use `--phase lifecycle` to check that timing out an active inference releases the provider connection, guest process and operation directory. Model admission is supplied by the fixture. To exercise discovery and admission in a running Gateway, run the command below with Node 26. Use the installed OpenClaw npm root, the directory containing the plugin manifest, and a matching local guest image with Git. Repeat with the released Python skill to verify rollback.

```sh
node scripts/check-gateway-review.mjs <npm-install> <autoreview-plugin-directory> <guest-skill> <local-image>
```

The fixture opens two authenticated chat sessions through the installed CLI. Each actor reads the installed skill by name and invokes the caller-bound tool. The allowed reviewer must receive frozen changes without tools and report line 3. The denied reviewer must receive zero requests.

## Qualify distribution packages

On each Linux architecture, run `bash scripts/check-linux-abi.sh target/distribution` after the package rehearsal. It checks the archive digest, starts the extracted executable with immediate symbol binding on Debian 12 and 13, and verifies the bundled guest skill and build identity. The pinned containers run read-only with networking disabled.

On a development machine with Rust, Git, Node, npm and tar:

```sh
cargo build --locked --release
cargo package --locked
node scripts/qualify-packages.mjs target/release/autoreview target/distribution
```

On Windows, use `target/release/autoreview.exe`. Choose a new output directory on each run. The rehearsal packs and extracts the native archive, installs the npm wrapper by name and resolves its matching platform package offline, then installs the extracted Cargo crate with its lockfile and captures a committed file with that executable. CI also exercises a temporary Homebrew formula on macOS. Successful main-branch qualification signs the development artifacts with GitHub build-provenance attestations and verifies each executable against its source commit.

`--build-info` reports the Rust target triple, executable digest and source revision. Cargo registry builds read the revision from the crate's VCS metadata. CI sets `AUTOREVIEW_BUILD_REVISION` when building a checkout. A locally built dirty crate or a checkout build without that input reports a null revision.

Use the current Python release for production reviews until the parity gates in the specification pass. Development packages are available as artifacts of qualified CI runs.

## Qualify and promote a release

Main CI assembles all six native builds into one candidate, verifies embedded executable and skill bytes, and attests the result. The designated Linux x64 builder supplies the crate and common npm wrapper. The release manifest identifies each target, its qualified OS and its ABI.

Windows Server 2022 qualification requires the pinned Codex 0.179.0 operator to refuse unavailable MXC before session or provider activity, with no report and complete fixture cleanup. It still requires positive Claude operator, reviewer and package checks. The [observed Server refusal](https://github.com/openclaw/autoreview/actions/runs/51688785687/job/159781819896) matches the [pinned vendor assertion](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/exec-server/tests/file_system_windows.rs#L418-L426). A different error, timeout, crash or unexpected success fails qualification; this negative contract cannot admit a production release.

Once the migration acceptance gates pass, create a signed annotated version tag on the exact successful main commit. Dispatch the Signed release candidate workflow **on that tag** with its main qualification run ID. Every signing run, including a rehearsal, requires an administrator-enrolled Windows 11 x64 client with the fixed `autoreview-windows-11-x64` runner label. It needs Git with Bash, GitHub CLI, and native MXC support for the pinned Codex operator. The workflow does not enroll or configure that runner. The six-target development CI attestations remain available without it.

The desktop job verifies the exact CI archive and provenance before running the pinned Codex MXC and Claude operators with isolated homes and loopback inference. No registry or provider credentials are supplied to that job. Its receipt records client build, native architecture, source and package digests, both successful operator reports and cleanup. Signing rechecks the tag and the raw receipt's release run, producer attempt and immutable artifact ID, preserves the original CI manifest bytes, and binds a canonical public receipt hash into the release manifest. Transient release-run and artifact IDs remain in the workflow evidence, so identical qualified inputs retain identical public bytes on retry. A separate runner verifies the signed manifest and public receipt against the same raw artifact. Re-running failed downstream jobs can reuse the successful desktop proof from that workflow run; a new workflow run needs its own desktop proof. A signing rehearsal leaves public registries untouched.

Select publication only for an admitted release. The workflow verifies GitHub asset readback, the published crate and all seven npm tarballs. It tests public archive and npm installs on six runners before promoting a stable wrapper. For the first crate use the authorized initial publisher in the `crates-io` environment, then enroll the workflow for trusted publishing. Each npm name needs scope creation or trusted publisher enrollment. The `npm-stable` environment owns dist-tag access. The signed `autoreview.rb` asset is the input for the separate tap migration. Keep the previous formula and release available for rollback. [Cargo publishing](https://crates.io/docs/trusted-publishing) · [npm trusted publishing](https://docs.npmjs.com/trusted-publishers/)
