# AGENTS.md — working on Foldover

Foldover syncs folders between local disks, NAS shares, SFTP servers and
paired Macs and Linux computers, previewing every change before it runs. A
portable Rust engine runs in a background agent; native UIs use SwiftUI on
macOS and GTK4/libadwaita on Linux. [`PLAN.md`](PLAN.md) is the source of truth
for scope and design; [`docs/research`](docs/research/README.md) holds the
evidence.

**Status:** P2–P5 implemented, P6 in progress. Local, SFTP and
paired-computer pairs preview, sync, archive, resolve conflicts, undo and run
on schedules or changes, guarded by leases, canaries and gates; update
checks read the GitHub release feed. The Linux GTK desktop and its packages
are a preview, not a qualified release. Release qualification (device
matrix, 100k-seed nights, beta) remains.
Measurements and limits live in `docs/adr/`.
The roadmap is PLAN.md §7.

## Toolchain

- **Rust:** rustup. `rust-toolchain.toml` pins 1.99.0 with rustfmt,
  clippy and the Apple-silicon target; rustup installs it on first use.
- **macOS app:** macOS 27+, Apple silicon, Xcode 27+, XcodeGen 2.46.0
  (`brew install xcodegen`; CI pins the release by SHA-256).
- **Linux app:** GTK 4.10+, libadwaita 1.5+ and libsecret; see
  `linux/README.md` for Fedora and Debian development packages.
- **Scripts:** shellcheck (CI pins 0.11.0).
- **Releases:** `lkm-release` from
  [L-K-M/release-tool](https://github.com/L-K-M/release-tool)
  (`./install.sh`).
- **Dependency audit:** `cargo install --locked cargo-deny@0.20.2`.
- **Doc checks:** Python 3 and Node 22 (`tools/doccheck`).

## Commands

| Task | Command |
|---|---|
| Workspace CI gate on Linux (fmt, clippy, tests, docs, layer check, FFI drift) | `cargo xtask ci` |
| GTK unit tests (Linux) | `cargo test --locked -p foldover-gtk --features desktop` |
| GTK and agent smoke with synthetic folders (Linux) | `scripts/build.sh app && bash linux/smoke.sh` |
| Peer identity and pairing smoke (isolated Linux D-Bus and keyring) | `python3 linux/peer-smoke.py` |
| Layer check only | `cargo xtask check-layers` |
| Agent/CLI process lifecycle smoke | `cargo xtask agent-smoke` |
| Simulation on disk images of each file system (macOS) | `scripts/device-matrix.sh [WORK_DIR]` |
| Fuzz every parser longer (nightly runs 500k cases) | `PROPTEST_CASES=500000 cargo test --release --workspace -- fuzz_` |
| Benchmark budgets (scan, hash, plan, DB) | `cargo xtask bench-check` |
| Regenerate the Swift bindings (commit the result) | `cargo xtask ffi --bindings-only` |
| Bindings + arm64 XCFramework (macOS) | `cargo xtask ffi` |
| Dependency licenses and advisories | `cargo deny check` |
| Check the app's Rust license notices (CI's `deny` job) | `python3 scripts/rust-notices.py -p foldoverd -p foldover-cli -p foldover-ffi --target aarch64-apple-darwin --overrides licenses/rust-overrides.json --own-license Unlicense --rust-std Rust-Licenses.html --check` |
| Generate the Xcode project | `xcodegen generate --spec apple/project.yml` |
| UI tour: drive the Debug app on canned data, screenshot every stop (macOS; the `ui-tour` workflow uploads them) | `xcodebuild test -project apple/Foldover.xcodeproj -scheme FoldoverUITour` |
| Build everything this host can → `dist/` | `scripts/build.sh [core] [app] [--debug] [--clean] [--check]` |
| Build, then install the app into `/Applications` (the app restarts its agent when it opens) | `scripts/build.sh app --install` |
| Test `--install` against a fake macOS toolchain | `bash scripts/test-build-install.sh` |
| Release (macOS, X.Y.Z only; the pushed tag publishes the app zip) | `scripts/release.sh X.Y.Z [--push]` |
| Package the ad-hoc-signed app zip (macOS) | `bash scripts/package-app.sh OUT.zip DERIVED_DATA` |
| Doc links, anchors, fences, tables | `python3 tools/doccheck/checkdocs.py .` |
| Mermaid diagrams | `npm --prefix tools/doccheck install --no-save mermaid@11 jsdom@25` once, then `node tools/doccheck/mmdcheck.mjs .` |

`cargo xtask ci`, `cargo deny check`,
`shellcheck scripts/*.sh linux/*.sh linux/flatpak-launch` and the two doc
checks mirror the Linux CI jobs; the macOS job additionally runs the
Apple-target tests, builds the XCFramework, and runs `xcodebuild build test`.
The `linux-desktop` and `linux-fedora` jobs also build packages and run the
GTK and peer smoke tests.

## Layout

| Path | What |
|---|---|
| `crates/` | The Rust workspace, one crate per box in PLAN.md §4.4 |
| `xtask/` | Task runner: `ci`, `check-layers`, `ffi`, `check-ffi` |
| `layers.toml` | The allowed dependency graph `check-layers` enforces |
| `linux/` | The GTK4/libadwaita desktop, native and Flatpak packaging, and Linux smoke tests |
| `apple/project.yml` | XcodeGen spec for the app and its tests |
| `apple/Foldover/` | The SwiftUI app: `App/`, `Intents/`, `Views/`, `ViewModels/`, `Stores/` |
| `apple/FoldoverCore/` | Swift package over the Rust core (generated bindings) |
| `apple/FoldoverSystem/` | Native service-registration boundary, imported only by stores |
| `apple/FoldoverUITests/` | The UI tour; `-foldover-fixtures` (Debug only, `Stores/Fixtures.swift`) feeds it canned agent answers |
| `scripts/` | Build/release orchestration, agent embedding and process smoke |
| `licenses/` | Overrides and third-party texts for the app's license notices |
| `tools/doccheck/` | Documentation checks run by CI |

## Architecture rules

- **Layering** (PLAN.md §4.1, §4.4): a crate depends only on the crates
  `layers.toml` lists for it, plus the vocabulary crates `foldover-types`
  and `foldover-proto`. Calls back up go through traits defined by the
  lower layer. Editing `layers.toml` is a design change: justify it in
  the PR.
- **Drivers own the mechanics:** raw file I/O, OS APIs, sockets and
  SQLite live only in `foldover-fs`, `-watch`, `-net`, `-db`, `-os`.
- **One engine process:** sync state has a single writer, the `foldoverd`
  agent (PLAN.md §4.2). UIs and the CLI are clients.
- **Swift app** (PLAN.md §4.5): Views → View models → Stores →
  FoldoverCore and FoldoverSystem. Only stores import those modules.
- **Linux app** (PLAN.md §4.12): GTK owns widgets on the main context and
  uses `foldover-client` for agent calls. Only the host boundary starts the
  user agent. Keep slow work off the GTK main thread.
- **API shape:** private by default; enums, never boolean parameters.
- **Identifiers:** `ch.lkmc.foldover`, lowercase on every platform
  (owner decision; it overrides the fleet's CamelCase rule for macOS
  bundle IDs). Sub-identifiers scope under it: `ch.lkmc.foldover.agent`,
  `ch.lkmc.foldover.tests`.
- **Owner decisions:** PLAN.md §10 records the scope: free and open-source,
  no sponsorships, macOS 27 on Apple silicon, endpoint-local archives,
  peers gated at P5, and ad-hoc signing without notarization.
- **Unsafe:** only small, audited macOS driver-binding modules may contain
  hand-written `unsafe`, behind safe interfaces with `SAFETY` comments and native
  tests (owner decision, 2026-10-17). Other layers keep the workspace prohibition.
  `foldover-ffi` separately permits generated UniFFI scaffolding; it contains no
  hand-written `unsafe`.

## Generated files

- `apple/FoldoverCore/Sources/` and `Headers/` are generated by
  `cargo xtask ffi`, committed, and drift-checked by `check-ffi`. Never
  edit them by hand.
- `apple/Foldover.xcodeproj` is generated from `apple/project.yml` and
  gitignored; edit the spec. The app's Info.plist is generated from build
  settings (`INFOPLIST_KEY_*`).
- `FoldoverCoreFFI.xcframework` is built on macOS and gitignored.

## Versioning

One version, in `[workspace.package]` of `Cargo.toml` and
`MARKETING_VERSION` in `apple/project.yml`. `scripts/release.sh` moves
both (the engine bumps the spec; `sync-cargo-version.sh` follows with
Cargo). Internal path dependencies carry no version requirement, so a bump
never breaks the build.

Describe every user-visible change under `## [Unreleased]` in
`CHANGELOG.md`. A release moves those entries under its version
(`scripts/roll-changelog.py`), and the GitHub release publishes that
section; a release with nothing under Unreleased is refused.

## Footguns

- UniFFI is pinned to `=0.33.0` in `foldover-ffi` and `foldover-bindgen`,
  and `deny.toml` names each UniFFI crate's version in its MPL-2.0
  exceptions. Bump them together, then regenerate the bindings.
- UniFFI's Swift 6 support is partial: async exports are not fully
  `Sendable`. Route callbacks through one actor (PLAN.md §4.5).
- A Swift property named like an exported function shadows it; call the
  function module-qualified (`FoldoverCore.coreVersion()`).
- `scripts/release.sh` reads the version through the generated Xcode
  project, which needs the XCFramework; the stub builds both when
  missing.
- SwiftUI's `.inspector` beside a `NavigationSplitView` quits the app
  with AppKit's layout-loop exception once the window gets narrower
  than its columns (macOS 26 and 27). The main window's inspector is a
  pane in the detail instead; `LayoutStressTests` checks it.
- Service Management retains an ad-hoc agent's exact code constraint
  by launchd label, even across unregister/register. `embed-agent.sh`
  stamps the signed helper's code hash into its launchd label, while
  its signing identifier stays `ch.lkmc.foldover.agent` for private
  IPC. `BackgroundAgent` migrates previous enabled jobs, stops all
  previous labels and verifies their absence before starting the new
  one. It preserves a disabled or unapproved Login Items choice. A
  running agent also refuses a changed app until restarted (ADR 0006).
  `scripts/test-agent-registration.py` checks consecutive real signed
  updates under an isolated namespace. Never `launchctl kickstart`
  the agent after an install.

## Licensing

- Foldover's own code is Unlicense (`LICENSE`). Keep the crates'
  `license`, the README and other license statements consistent with it.
- Before adding a dependency, vendored file or bundled asset, confirm
  its license allows redistribution in the app. `deny.toml` gates the
  licenses; never vendor third-party code without its license file.
- `embed-agent.sh` runs `scripts/rust-notices.py` to write
  `Third-Party-Notices.txt` and `Rust-Licenses.html` into the app's
  `Contents/Resources`. It fails on a linked crate without license
  text: record the gap as a commented entry in
  `licenses/rust-overrides.json`, never drop it. Keep the `deny` job's
  check and `package-app.sh`'s notice checks passing.

## Mac checks on GitHub

Pull requests and branch pushes skip GitHub's Mac jobs. Before merging a
Mac-specific change, run the build and tests locally on a Mac or start
`gh workflow run ci.yml --ref <branch>` and wait for it to pass. Release
tags require the full CI suite, including the Mac job.

The device matrix still runs nightly and on demand. Start the UI tour
and the Mac spike jobs manually with their respective workflows.

<!-- shared-rules:start -->

## Working practices

- Follow explicit task instructions over the default workflow below.
- Writing the code is not finishing the task. A task is finished when
  its changes are merged to main through a PR that passed CI and review,
  or when the user explicitly accepts a different end state.
- Start every task on current code. Fetch first, then cut the task
  branch from origin/main — never from a stale local branch or an old
  checkout. To continue existing work, rebase or merge the latest
  origin/main into it before editing. Never overwrite existing work to
  update.
- Resolve ambiguity before making consequential changes. State low-risk
  assumptions; ask when scope, safety, or expected behavior is unclear.
- Keep changes focused. Do not modify unrelated code, formatting, or comments.
- Prefer surgical edits over whole-file rewrites when the result is equivalent.
- Stage only intended files. Inspect the diff before committing.

## Communication

- Be concise, factual, and direct. Preserve necessary context and uncertainty.
- Avoid praise, motivational filler, emojis, and em dashes in new prose.
- Address the reader directly in user-facing copy.
- Report what was verified and what remains unverified. Never imply that an
  unavailable check passed.

## Code design

- Prefer early returns and shallow nesting. Separate logical blocks with
  blank lines.
- Use descriptive constants or enums for meaningful or repeated values.
  Use existing standard definitions for protocol/specification constants.
  Keep obvious, one-off values inline.
- Use enums for behavioral modes that would otherwise require ambiguous
  boolean arguments.
- Default members to private. Widen visibility only for required consumers,
  and review the change as an API design decision.
- Follow the repository's declared dependency boundaries. UI and controllers
  must use application services rather than directly accessing databases,
  subprocesses, sockets, or other low-level mechanisms.
- Encapsulate low-level mechanics behind domain-oriented interfaces.
- Reuse genuinely shared logic. Avoid speculative abstractions and layers
  that only forward calls.
- Prefer pure functions for business rules and immutable data where practical.
  Isolate side effects; document non-obvious state ownership or synchronization.
- Explain non-obvious intent, constraints, and tradeoffs in comments.
  Do not narrate obvious code. Add examples or diagrams when they clarify it.

## Validation and errors

- Validate untrusted input at entry points. Where practical, represent valid
  states in types and enforce persistent invariants in database schemas.
- Represent absence and failure explicitly.
- Use assertions for internal programming invariants, not external-input
  validation or required runtime error handling.
- Prefer explicit, actionable errors over silent failure or undocumented
  fallback. Document intentional recovery behavior.
- Never report a skipped or failed operation as successful.

## Bug fixes

1. Identify the root cause and define an observable success criterion.
2. Add a regression test and observe the relevant failure before fixing it.
3. Implement the fix and observe the test passing.
4. Check surrounding behavior for regressions and architectural consistency.

If an automated regression test is impractical, document the reproduction
and verification procedure. State any inability to reproduce the failure.

## Verification

- Run relevant tests and lint after changes.
- Choose coverage by affected behavior and risk, not patch size.
- Use integration or end-to-end tests for critical workflows and boundaries;
  test isolated business rules at the lowest effective level.
- Run broader suites for cross-cutting or high-risk changes, and the full
  required release checks before releasing.
- Validate the requested command, options, platform, and configuration.
  Unrelated green CI is not proof that the reported problem is fixed.
- Recheck after the final edit. Distinguish local checks from CI results.

## Commit messages

- Use a capitalized, imperative subject without a final period.
- Target 50 characters; never exceed 72.
- Separate the subject and body with one blank line.
- Wrap body text at 72 characters.
- Explain what changed and why. Leave implementation mechanics to the code.

## Implementation and review

Unless explicitly instructed otherwise:

1. Work on a focused branch cut from the latest origin/main and open a PR
   against main before reporting the task as done.
2. Inspect CI results and completed review feedback for the latest commit.
   A successful reviewer job does not mean the review found no problems.
3. Address important findings or explain why they do not apply. Handle minor
   findings according to the stopping rules below.
4. Evaluate each fix in the surrounding project, add regression coverage,
   and rerun affected checks before pushing.
5. Repeat until a stopping criterion is met.
6. Merge without asking again once the stopping criterion is met, required
   checks pass on the latest commit, and no unresolved blockers or required
   human review requests remain.

### Reviewer context limits

The automated PR reviewer does not see the user's original prompt or
conversation. It may suggest changes that go against or beyond what the
user asked for. Do not implement such suggestions. Note each conflict and
report it to the user at the end of the thread.

### Automated review stopping rules

Judge findings by verified impact, not the reviewer's severity label.
Important findings concern correctness, security, data loss, broken builds,
or materially degraded behavior/performance.

Track completed review rounds and consecutive rounds without important
findings. Reruns of the same revision and integration failures do not count.

- No applicable actionable feedback: finish immediately.
- First minor-only round: optionally fix worthwhile, low-risk findings.
  Do not manufacture another push merely to obtain another review.
- Two consecutive rounds without important findings: stop responding to
  automated nitpicks, even if actionable minor suggestions remain.
  Defer worthwhile leftovers rather than continuing the cycle.
- A confirmed important finding resets the minor-only streak. Address it
  and verify the fix before continuing.

After ten completed rounds, enter stabilization:

- Stop optional cleanup, refactoring, and nitpick fixes.
- One completed review without confirmed important findings is sufficient
  to finish, even if minor suggestions remain.
- Continue only for confirmed important defects. If resolving them stalls,
  report the blockers rather than continuing indefinitely.

These limits end optional automated-feedback work. They do not waive
confirmed blockers, unresolved human review requests, or required checks.

### Reviewer integration failures

After two consecutive reviewer-integration failures, stop and report the
review gap. Do not treat failures as approval. An explicit user instruction
may waive review; report that waiver rather than claiming review passed.

## Ending a task

- A task ends with its changes merged to main — not with code written,
  and not with a PR merely opened. An open PR is work in progress:
  monitor CI on the latest commit, address review findings per the
  stopping rules, and merge once the criteria are met.
- Never finish with uncommitted changes or unpushed commits in the
  worktree. Commit, push, and open or update the PR first.
- If a step is impossible (missing push access, CI failure, reviewer
  outage), report the exact blocker instead. Never present unreviewed or
  unmerged work as finished.
- Before finishing, confirm: the requested behavior is implemented
  without unrelated changes; relevant checks pass on the latest code;
  important review findings are addressed or rejected with reasons;
  deferred suggestions, remaining risks, and validation gaps are
  disclosed.
- The final response states where the work stands: branch, PR, CI
  status, review rounds completed, and whether it is merged.

<!-- shared-rules:end -->
