---
name: autoreview
description: "Run an independent, structured review of a Git commit, branch or local changes when requested."
---

# Auto Review

In an OpenClaw sandbox, call the session's `autoreview` tool with the requested scope. For example, to review HEAD, pass `{"mode":"commit","commit":"HEAD"}`. Supply a model override only when the operator requests one. The Gateway admits the reviewer under the caller's identity. Read the returned report and status. If the tool is unavailable, report that to the operator so they can enable the plugin and its sandbox tool policy. End the sandbox workflow here.

## Standalone CLI

Run the executable from this installed skill's `scripts` directory with the working directory set to the repository under review. On Windows use `scripts/autoreview.exe` or `scripts/autoreview.ps1`. Use the absolute path from the selected skill installation. Keep the selection outside the candidate repository.

Choose the scope the operator requested:

- `--mode commit --commit HEAD` reviews the named commit against its parent, including an initial commit.
- `--mode branch --base <ref>` reviews the change from the merge base to the current branch head. For a reviewed `.sql.gz` or `.json.gz` file, use the archive path and decoded text line. For committed CSV or TSV with invalid UTF-8, add `--escape-non-utf8` and report the original path and line. For changed PNG, JPEG and WebP files, select Codex and report image findings at line 1. Add `--review-deleted-images` if the operator wants to inspect a removed image.
- `--mode local` reviews staged, unstaged and eligible untracked changes. A staged defect that is fixed only in the working tree still requires a finding.

Select `--engine codex`, `pi` or `claude` for text reviews. Use `--engine amp` on Linux or macOS with a trusted installed Amp CLI and explicit `AMP_API_KEY`. Direct `--engine openclaw` requires a POSIX host and a CLI with restricted agent execution. Use a trusted installed CLI and its qualified authentication route. For native Codex, use the operator’s external file login or supply `CODEX_API_KEY` through the environment. The saved account’s workspace policy applies to both. Keep credentials out of commands, output and source. Run `--dry-run` to check capture and reviewer prerequisites before inference.

Supply `--prompt` or `--prompt-file` for additional instructions and `--dataset` for supplementary evidence. On a commit or branch, supply `--source-context` for partitionable committed context or `--source-context-file` to repeat the whole file on every pass. For an explicitly allocated text branch, pass the operator’s v1 manifest with `--review-batches PATH`. Review each assignment as written and check its completion in `review_allocation`. Select `--max-priority P0|P1|P2|P3` to set the widest accepted priority. The default is P0. Use `--require-finding` when the operator requires a specific finding. Use `--output` to save the displayed report. Use `--json-output` and `--status-output` with distinct trusted output paths outside the candidate. The status distinguishes a scoped clean review, accepted findings, incomplete coverage, an unavailable reviewer and interruption. Check the status for the current invocation before interpreting a report left on disk.

Verify each actionable finding against the frozen target, file and line. Keep index-only defects distinct from working-tree defects. Surface incomplete or failed reviews to the operator. Send a hosted PR review request only when the operator or owning workflow specifically requests one.

When the operator requests a comparison of reviewer instructions, run `autoreview replay cases.json` from the reviewed repository. The plan supplies old and new prompts and expected text for full commit IDs. Each comparison requires two complete Codex reviews.
For benign reviewer calibration, use `scripts/test-review-harness --fixture benign` or PowerShell `scripts/test-review-harness.ps1 -Fixture benign`. Add `--engine` or `-Engine` to select a reviewer.


This development skill covers the native routes above. The released Python skill remains available for the production OpenClaw plugin and the wider evidence contract.
