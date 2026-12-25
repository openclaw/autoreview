# Changelog

## Unreleased

* Native Codex reviews stop before inference when the selected credential store would load personal instructions. File-backed logins and explicitly selected review providers continue to use a private instruction directory.

* Invalid Claude fallback selections now stop before capture or status replacement. This includes a fallback configured in the environment for a different reviewer.

* Benign calibration recognizes ordinary files in its temporary Windows checkout and rejects temporary directories inside the operator’s checkout.

* Exported Windows launchers preserve native output and exit codes when `PATHEXT` omits `.EXE`. Missing or invalid executables now fail. The harness launcher forwards `-Help` and `-h` as one native argument.

* Local and automatic reviews now accept `core.attributesFile` and `diff.orderFile` rules inside the checkout. Their private copies preserve Git’s attribute precedence and requested patch order across reviewer passes.

* Local reviews honor Git hunk settings, driver binary classification and hunk-header patterns from repository configuration and its includes. External diff commands and text converters stay disabled.

* Local reviews accept repositories with configured diff tools, colors, word splitting and statistics. Git validates the display settings and capture uses a plain-text patch.

* Local review now writes private Git settings together. A single-pass macOS ARM64 fixture with eight configured index and checkout settings used 75 Git processes, down from 102, and delivered the same prompt.

* Review checkouts containing tracked symlinks. Local, branch and commit reviews show a changed link’s target spelling. Git checkouts using `core.symlinks=false` keep the same index semantics.

* Require positive Windows 11 x64 Codex MXC and Claude operator proof before release signing. The signed manifest binds the qualified receipt and exact CI archive; development CI attestations remain independent of desktop enrollment.

* Show reviewer controls and calibration commands in installed help. A missing argument before `--dry-run` now exits before repository or reviewer startup.

* Run the released benign reviewer calibration with `autoreview harness --fixture benign`, including from outside a Git checkout.

* Compare old and new instructions against pinned commits with `autoreview replay cases.json`. Exported skills include POSIX and PowerShell replay launchers. Review options also accept attached values such as `--prompt=TEXT`.

* Commit reviews include the message and diffstat when every changed path can be disclosed.

* Local and automatic review respect cone and non-cone sparse worktree rules, including a staged regression corrected only in the working copy. A manually skipped in-scope file stops capture.

* Local and automatic review can capture split indexes in primary and linked Git worktrees. A staged defect remains reviewable after the working copy fixes it.

* Local and auto reviews accept repositories with unused Git filters. A working file that requires executable conversion stops the review before inference.

* Local and auto reviews honor repository-local `info/attributes` overrides while capturing changes. A change to the rules that invalidates captured evidence prevents report publication.

* Codex can reuse the operator’s configured provider after confirmed logout or a qualifying subscription failure. A retry rechecks the source and preserves usage from both attempts. `--codex-no-fallback` disables the switch.

* On POSIX, `--codex-route API_HOSTNAME` can select a unique configured endpoint with private bearer or command authentication. The host must match exactly and the configuration must be under trusted ownership.

* Codex reviews can select a configured Responses provider with command authentication and a frozen model catalogue. The provider’s SSE idle interval and the absolute review timeout are enforced independently. Codex credential-store selection preserves the namespace of external keyring, auto and ephemeral logins. On Linux, keyring and auto reviews can reuse the operator’s unlocked Secret Service session.

* Commit, branch and local reviews now capture changed submodule pins and their selected URLs. Auto mode recognizes pin-only changes. Dirty submodule contents stop a local review before inference.

* Local reviews now accept staged and unstaged binary deletions. A text replacement after staging the removal retains its independent source identity.

* Branch reviews accept v1 allocation manifests. Each assignment binds its original Git hunks and selected committed context. Reports preserve per-assignment coverage, prompt identity and completion.

* Codex branch reviews attach the committed PNG, JPEG and WebP versions on every pass. Add `--review-deleted-images` to include former pixels.

* Committed binary deletions can be reviewed using their path, mode and object ID. Ordinary text capture verifies both blobs and spools the Git hunks directly.

* Branch, commit and local reviews omit sensitive text before inference. Ordinary tracked configuration and documented examples remain reviewable. Modified committed files send only their Git hunks.

* Plain-text branch dry-runs print the v0.12.0 bundle identity for assignment manifests. The digest includes the operator's original base label, Git's diffstat and the full patch.

* Local and automatic reviews work before the first commit. A staged-only defect stays attributable to the index, and creating or changing the unborn branch during review preserves the previous report.

* Codex displays streamed review progress and can export first-attempt local observations on private POSIX storage. Timeout, interruption and fallback retain distinct stage evidence.

* Branch reviews accept `--escape-non-utf8` for legacy CSV and TSV. Review hunks distinguish invalid source bytes from literal backslashes and retain their committed line numbers.

* Native Codex can use an external file login, preserve workspace-managed policy alongside an explicit API key, and retain refreshed credentials across isolated reviewer invocations.

* Branch reviews compare compressed SQL and JSON from the frozen Git range. Each review fragment binds both archive sides and attributes findings to decoded lines.

* Native Codex uses the v0.12 model access fallback and service-tier controls, revalidates the candidate before retrying, stops on sustained authentication failure, and retains billed usage when the terminal stream is invalid.

* Clean branch reviews export the OpenClaw v1 preflight block with the frozen range, executable identity and finding counts. Windows human reports use platform text line endings.

* `--output` archives the operator report, including filtered findings and incomplete provider observations. Repeated `--require-finding` arguments check accepted findings before merge and can make a review incomplete. Proxy credentials are redacted from the published report.

* Native Amp reviews on Linux and macOS verify the CLI, isolated plugin inventory and MCP denial before exposing review content. Execution checks the private result, outer stream and observed exit code before publishing.

* Branch and commit reviews can supply supplementary source from the frozen Git revision with `--source-context` or `--source-context-file`. The intact form repeats on every pass. Both check the checkout and Git blob before accepting a result.

* The POSIX development binary prepares, submits and validates OpenClaw guest reviews. Sandbox clients can verify the protocol of their installed skill and use native run, request and respond commands without Python. Automatic target selection checks local changes first and uses the PR base on a clean branch. Registered nested worktrees keep their own review scope.

* Release qualification assembles and inspects one six-target candidate. The tag workflow verifies its CI provenance and signs the release manifest with Sigstore. Explicit promotion verifies published GitHub, Cargo and npm bytes and public archive/npm selection before advancing a stable npm tag.

* Native archives include the matching agent skill. A binary from Cargo, npm or a release archive can export a version-bound copy or linked installation and verify its receipt offline. Windows includes a PowerShell launcher. Package qualification installs the npm wrapper by name and exercises the published Python Homebrew formula upgrade and rollback on disposable runners.

* Direct OpenClaw reviews on Linux and macOS supervise restricted agent execution with private stdin. The status records the effective model and publication rechecks the external config and included files. The engine timeout now accepts fractional seconds and honors `AUTOREVIEW_ENGINE_TIMEOUT_SECONDS`.

* Native Pi and Claude Code reviews own capture, process supervision, result validation and publication. Pi requires 0.79.0 or later and disables tools. Claude supports read-only web tool rules, empty tool inventories, buffered JSON and streamed JSONL. Kimi reports the released private-input refusal.

* Native Codex reviews accept repeated `--prompt`, `--prompt-file` and `--dataset`. Instructions stay intact on every pass. Dataset fragments carry byte offsets and are checked against every assigned change. Replacing a selected evidence file invalidates the review before publication.
* Windows local review supplies Git with the verified drive or UNC spelling of its temporary index directory.

* The native commit and branch routes stream admitted UTF-8 blobs and unified diffs into private temporary files. Reviews can deliver more than 64 MiB of committed text while holding one bounded prompt in memory. Local capture retains its 64 MiB limit.

* Development qualification compares capture, terminal reports, mixed findings and POSIX guest submission against v0.12.0 and v0.9.1. Blank commit, base and output arguments fail before touching existing status files.
* Native Codex reviews now split larger commit, branch and local text changes across bounded prompts. Multi-pass reports preserve per-pass conclusions, staged-only findings and their source records. A later reviewer failure preserves the previous report. Use `--max-review-passes` to limit calls before dispatch.
* The development Codex runner can review explicit-base branches and local staged, unstaged and untracked regular text in one pass. Mixed local findings must bind their line and excerpt to the frozen index or working-tree version.

* The development executable can perform a single-pass Codex review of a root or single-parent text commit with an explicit API identity. Capture, process supervision, scope validation and report/status publication run in Rust. On Linux the Codex sandbox preflight uses the isolated home and executable search path. The production skill continues to select the released helper.

* Committed-file identity capture verifies Git and content hashes in one streamed read and uses no temporary file. The hash implementation uses ARM SHA instructions when available.
* Native terminal decoding covers direct, wrapped, fenced and event-stream responses. Amp stream validation binds the reported tool call to its result. OpenClaw completion validation checks terminal success and model selection.
* Terminal decoding reads the final JSONL record first and skips interim report extraction when a JSON array contains a terminal result.
* Markdown-fenced results accept the line boundaries recognized by the released helper, including CR-only output. JSONL continues to use literal LF.
* POSIX Amp completion reads the private report after verifying the stream and observed exit. Error artifacts take precedence, and linked or shared result files are refused.
* OpenClaw qualification now generates the restricted review policy in Rust. Tests compare it with v0.9.1 for default, named-agent and per-provider grants.
* Reviewer qualification compares the native decoder against v0.9.1 through real CLI entry points on a synthetic regression. Codex, Claude, Pi and OpenClaw can run with deterministic loopback providers in the OS matrix.

* Build info identifies the Rust target and source revision for CI and packaged Cargo builds. Qualification installs the extracted crate offline and exercises its installed binary.

* Linux and macOS integrations can submit a complete response to a live v0.9.1 OpenClaw exchange with `autoreview --native-submit`. Run, pass and prompt identity are verified before publication.
* The development executable supports streaming capture of a single committed regular file and a content-addressed version probe. CI exercises development Cargo, npm and archive packaging on six native runners and Homebrew installation on the two macOS runners.
