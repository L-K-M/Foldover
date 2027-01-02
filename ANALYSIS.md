# Foldover improvement backlog

Foldover previews and syncs folder pairs through one Rust agent and native
Mac and Linux apps. Archives provide endpoint-local, short-term recovery.

Consolidated 4 November 2026 from the prior Sol/Fusion/Mimo/Muse/Step reviews
and the local Sol review of `origin/main` at `d081589`. Historical identifiers,
evidence and acceptance conditions are retained for unresolved work. Source
line numbers describe their review baseline unless current evidence is stated.
Stronger historical priorities are preserved when optional findings overlap.
Resolved entries, obsolete PR result tables, findings implemented in open PRs
209–211 and 213–228, and work merged through PR 212 are omitted. Feature PRs
remain open for owner review unless already merged.

Linux consolidation 2 January 2027: session 08 reviewed the native GTK port at
`eba03750` and added the Linux desktop section below. Open PRs 334 and 335 are
implementation evidence, not merged delivery. Their CI was still queued when
this section was prepared; update that status from the PRs before release.

A later pass (session 06) added the LIN-08-18–LIN-08-27 entries and marked the
partial deliveries from open PRs 342, 367 and 368 in the relevant LIN
entries. Findings already covered elsewhere are not repeated: the menu and
shortcut help is covered by LIN-08-06, the archive run counts/bytes are covered
by LIN-08-10, and the novel ideas are retained in their existing
SOL/F-STEP/MIMO entries.

A further pass (session 09) added an engine-level Linux section: findings on
mounted shares and inotify that no earlier pass covered, and what running and
rendering the real window showed. Its twelve open PRs are listed there as
implementation evidence, not merged delivery; the entries they advance say so.

Session 10 (r270102-10) added its section below. Its eight PRs (336, 357,
358 and 360–364) were open and unmerged at consolidation. Every final revision
had aggregate CI success and zero actionable findings on its latest automated
review. These are implementation alternatives, not merged delivery; several
overlap earlier PRs, so the reconciliation notes are part of the backlog.

Session 04 (r270102-04) reviewed Linux distribution, packaging and updates
and added the last section below. Its four PRs (396, 397, 398 and 400) were
open and unmerged at consolidation. #397 and #398 have no automated review,
because the reviewer failed; read them as unreviewed. They are
implementation evidence, not merged delivery.

Session 01 (r270102-01) reviewed Linux history, archives, restore and undo
and added a section at the end. Its five PRs (343, 399, 402, 403 and 404)
were open and unmerged at consolidation, with green CI and no unaddressed
review finding. They are implementation evidence, not merged delivery.

Session 07 (r270102-07) reviewed the Linux agent's start, schedules, pausing
and background outcomes and added the last section below. Its four PRs (344,
394, 395 and 401) were open and unmerged at consolidation, every one with
green CI on its final revision. Like sessions 01 and 09, it rendered the
window in a container; its recipe is in its section.


The original review assumed one person, disjoint sync roots, 100k–1M tracked
files and interrupted large transfers. Linux source and CI evidence, simulations
and microbenchmarks do not qualify physical NAS behavior, native frame time,
mixed displays or VoiceOver. The current native store regressions passed; they
do not establish those broader performance or accessibility claims. Retained
scan-derived claims require reproduction before fixes, particularly lease races,
FSEvents replay, platform hardening and SwiftUI tab/layout behavior. The owner
retains hardware validation, hands-on VoiceOver and release decisions.

Current validation: the combined native app build and all 267 Swift tests passed.
The full native Rust gate remains blocked by unchanged foldover-fs tests
`root::extended::tests::changing_resource_forks_cannot_extend_the_observed_work_or_publish_a_digest`
and `root::write::tests::quarantine_stays_behind_where_a_run_leaves_it_alone`.
Targeted reruns reproduced both failures under umask 022; the feature changes do
not modify filesystem-driver or types code. Resource-fork progress includes an
OS-added 11-byte com.apple.provenance attribute, while the test compares it with
the fork length alone; Darwin also overwrites shorter forks without truncating.
These are test/host qualification issues, not evidence of new data loss. The
quarantine metadata issue below has independent native reproduction.

Preserve the single-writer engine, review-token approvals, endpoint-local
archives and layer boundaries. Automatic manual and scheduled runs are an
explicit owner decision (PLAN.md §3.6); optional UI ideas do not override it.

## Linux desktop review, 2027-01-02

Baseline: `eba0375026490567c3e57823fede6599306a98f6`. The review read all of
`linux/src`, Linux packaging and smoke scripts, Linux CI, the relevant
protocol/client/service paths, and the UX review, platform, states/copy and
LLM UI Smells guides. It used public source and synthetic data only. The
macOS review host had no GTK4/libadwaita development files, Xvfb or running
container runtime, so it did not render the Linux window. Treat visual and
frame-time statements as source evidence until Linux CI and a human desktop
check reproduce them.

### LIN-08-02: Stable, cached preview pages

Delivered in open PR 335, final reviewed commit `1cbee9d`, not merged at
consolidation.

Evidence: `widgets::pages` previously cleared rows for every request, had no
response generation, and refetched Previous. A replaced filter could leave an
obsolete request running. The pager now invalidates responses on navigation and
when its controls are destroyed, ignores stale responses before widget access,
and retains at most eight page widget trees. Previous/Next reuse cached pages.
This bounds widget retention but does not cancel the agent RPC itself.

Verification: the smoke test uses distinct synthetic pages, verifies cached
Previous issues no second load for page one, checks that only one page's rows
remain, and checks that a delayed response for a destroyed pager stays detached.
Generation unit tests cover navigation and pager destruction. The reviewer found
a real cache-hit defect: the current page was not cleared before appending the
cached page. Commit `1cbee9d` fixes it and strengthens the regression. Linux CI
and rendered verification remain required.

Session 10 alternative: open PR 357, final `83bc2d4`, adds a text Retry control,
preserves the failed cursor, disables Next after an error and rejects stale
responses with a generation counter. Its corrected test-only revision first
reproduced the missing Retry dead end; the final revision passed aggregate CI
and had zero actionable review findings. It does not implement PR 335's bounded
page cache or PR 372's below-row navigation. Reconcile all three. A delayed
older response arriving after Retry, and closing the owner during a request,
remain explicit acceptance cases.

### LIN-08-03: Scope busy state instead of disabling the window

usability and responsiveness — important

Also advanced by open PR 393 (session 09): the pair editor keeps its dialog
legible while it waits on the agent (spinner beside Save, a status line under
the form). `Window::perform` still makes the whole window insensitive.

Evidence: `Window::perform` makes the entire window content insensitive until
its work and follow-up catalog load finish (`linux/src/main.rs`). Slow SFTP
checks and confirmation dialogs therefore block reading, copying paths and
navigation. This blocks input; it is not evidence that Tokio work blocks GTK's
main loop.

Fix: disable only conflicting controls for the active operation, preserve focus
explicitly, and keep other pairs and paths readable. Show busy state beside the
initiating action and prevent duplicate writes to the same pair.

Acceptance: a delayed synthetic remote check leaves another pair and copyable
paths usable; duplicate Save/Preview for one operation is prevented; keyboard
focus returns to the initiating control.

Session 11 evidence: selecting a pair also goes through `Window::perform`, so
arrow keys pressed while the next pair loads are lost. `perform` ignores a
request while another one runs. Keep the sidebar usable and load the last
selection when the current request ends. Acceptance: press Down five times in
quick succession with a delayed agent and land on the fifth pair.

Session 11 also saw the window content grey out completely behind every
confirmation, on top of the dialog's own dim.

### LIN-08-04: Expose existing safety options in the Linux editor

missing features — important

Evidence: `linux/src/editor.rs` exposes mode, schedule, approval, three metadata
policies and exclusions, but preserves without editing size/age limits,
bandwidth, canary/gate and other engine options. The README redirects advanced
configuration to the CLI.

Fix: add grouped advanced rows backed by existing typed setters. Preserve
options the UI does not expose and explain options that affect recovery or
automatic execution.

Acceptance: every exposed option round-trips through edit/save/reopen; hidden
options remain byte-for-byte equivalent; invalid input stays in the form with an
inline, focusable error.

### LIN-08-05: Keep folder direction visible in every preview row

usability and visual layout — important

Evidence: rows and confirmations say Copy to A/B or Archive in A/B. The roots
are above a long scrolling preview, so users must remember which physical folder
each letter means, especially for reverse backup and mirror.

Fix: use Source/Destination for one-way modes and pair compact A/B identifiers
with the folder basename or a persistent route line. Keep filenames primary.

Acceptance: at 380px and wide widths, every destructive row identifies the
affected folder without hiding the filename; confirmation and completion use
the same names.

### LIN-08-06: Add preview search and keyboard guidance

missing features and accessibility — important

Evidence: Linux offers Previous/Next and Only conflicts, but no path search or
shortcut legend. The protocol supports a path cursor and kind filter, not a path
query. This is the Linux instance of SOL-04; retain that entry as the shared
server-side search design rather than creating a second implementation plan.

Fix: implement SOL-04's token-bound server-side path filter, then Ctrl+F and a
compact shortcut section in the main menu. Until then, disclose loaded-page
scope and never imply that an unseen page has no matches.

Acceptance: find a synthetic match beyond row 10,000 without downloading prior
pages; stale tokens fail; no-results and failed-search states remain distinct;
the core review flow works by keyboard with visible, restored focus.

Session 11: open PR 352 replaces Only conflicts with a filter for each kind of
change. Path search is still open.

### LIN-08-07: Make long previews an adaptive workspace

visual issues and layout problems — nice-to-have

Evidence: roots, summary, failures and the change pager share one vertically
scrolled clamped box (`linux/src/preview.rs`). The persistent action bar is
useful, but many failures can push changes far down. Editor/history dialogs use
fixed content sizes. No screenshot established clipping on the review host.

Fix: keep summary and primary action prominent, let the change list expand, and
move roots/recovery detail into a compact disclosure or width-aware pane. Use
libadwaita containers rather than nested cards.

Acceptance: render 100 failures plus 100 changes at 380px, 1000px and large text;
the current filter, primary action and recovery control remain reachable without
losing the filename or outcome.

### LIN-08-08: State evidence completeness and archive reachability

usability and missing features — important

Evidence: a preview can combine a bounded item/failure page with a much larger
failure total. Linux says only Showing the most recent archives when the
service's run cap is reached. This extends SOL-08 and SOL-10; use those entries
for the protocol and recovery design.

Fix: label evidence complete, partial or stale beside the summary; show bounded
versus total failures; add archive date narrowing and run cursors. Keep filters
and input on failed requests.

Acceptance: a synthetic scan with more failures than the response bound states
both numbers; an empty filtered result offers clear; an archive older than the
first 1,000 runs is reachable without loading every run.

### LIN-08-09: Preserve navigation context when the agent is offline

usability and visual design — nice-to-have

Status: partially delivered in open PR 368. The offline status now replaces only
the detail content, so the split view, sidebar and window chrome remain. The
remaining fix items (retain the last known sidebar, distinguish stopped,
starting, unavailable and safe mode) stay open.

Also advanced by open PR 370 (session 09): the last answer stays on screen
under a banner with **Start agent**; a page replaces the window only when
nothing is shown, and is rebuilt only when its content changes, so keyboard
focus survives. Stopped, starting and safe-mode states stay open.

Evidence: `Window::offline` replaces the whole split view with a status page,
discarding the selected pair and sidebar. Native recovery offers Start agent;
Flatpak asks the user to close and reopen.

Fix: retain the last known sidebar in a clearly stale/offline state where safe,
and place one contextual recovery action beside the error. State that folders
are unchanged and distinguish stopped, starting, unavailable and safe mode.

Acceptance: disconnecting the agent does not destroy navigation context;
reconnection restores the selection; recovery is keyboard reachable; no stale
status is presented as current.

Session 11: open PR 351 keeps the page under a banner when a running agent
doesn't answer. Keeping the sidebar while the agent is stopped is still open.

### LIN-08-10: Make Linux history and archives scannable

visual issues and usability — nice-to-have

Status: partial delivery in open PR 342. The empty archive and history states
now add explanatory lines.

Evidence: each history row carries seven counters and an optional message in a
long subtitle. Archive rows show a date while the run name is tooltip-only.
This extends MUSE-05g's archive counts/bytes proposal to Linux.

Fix: lead with outcome and time, show only relevant counters, keep full detail
in an expander, and make archive run names/counts visible without hover.

Acceptance: mixed completed, failed and needs-approval history is scannable at
520px and large text; outcome and exact time are not ellipsized; archive runs
can be distinguished by keyboard.

Session 11: open PR 349 leaves zero counts out of history and names the counts
of an undo correctly. Archive run names and counts are still open.

Session 01: open PRs 404 (`e62df670`) and 403 (`d1cc0b93`) say when each run
started and how long it took, title the dialog with its pair, and link a run
that archived or recovered files to those files. Archive counts per run
still need LIN-01-01, and the fixed dialog height is LIN-01-03.

### LIN-08-11: Pair destructive choices with accessible outcome labels

usability and accessibility — nice-to-have

Evidence: ordinary row actions use an icon-only Options button with a tooltip;
conflicts use Resolve. Keep A/Keep B and Skip once share one response list.
Confirmations otherwise name their actions well. This extends MIMO-19's
folder-naming work.

Fix: announce file and outcome, separate Skip from version choices, and name the
affected folder in the confirmation. Preserve review-token binding and avoid
adding confirmation to reversible navigation.

Acceptance: a screen reader announces more than Options; confirmation repeats
the selected action and folder; cancellation preserves the preview.

Session 10: open PR 358, final `71c157e`, adds actual roots and Source/Destination
roles to Sync and Undo confirmations, and the item plus roots to Keep both. The
context is selectable inside a bounded scrolling details area. Aggregate CI
passed and the latest review had zero actionable findings. Accessible row names
and maximum-length/non-UTF-8 layout at 200% text remain unverified. Reconcile
with PRs 346 and 347 and with LIN-09-15's conditional archive wording.

Session 01: open PR 399 (`5a82d5d2`) replaces Keep A and Keep B with Archive
in A, Restore to A, Update metadata in A, Keep A’s version and Keep B’s
version, and says what the next sync does in the other folder. Its smoke
checks that every response is whole at 380 px. A screen reader, the dark
style and 200 % text remain unverified; LIN-01-04 records the label limits
it met.

### LIN-08-12: Qualify Linux accessibility and native appearance

accessibility and aesthetics — important before release

Evidence: status uses symbolic icons plus `accent`, `warning`, `error` and
`dim-label`; text descriptions are present, which is good. The smoke test
disables animations but does not check contrast, reduced motion, accessible
names or large-text layout. SOL-14 remains the shared semantic-palette design.

Fix: use libadwaita semantic colors, keep text cues for every state, and verify
GNOME light/dark, high contrast and reduced motion. Avoid custom gradients,
decorative pulsing status dots and a web-style card grid.

Acceptance: rendered body text and essential controls meet WCAG AA; status is
understandable without color; reduced motion keeps content and progress visible;
keyboard and VoiceOver complete preview, approval, cancel and recovery.

### LIN-08-13: Clarify Linux service and update recovery

general issues and usability — nice-to-have

Partly delivered by open PR 370 (session 09): an agent of another version
gets a page with **Restart agent** (`systemctl --user try-restart`), the two
versions named, and advice to reopen when the window is the older one;
systemctl's complaints say what happened and what to do. A service status
section and an in-app automatic-startup choice stay open (LIN-09-08).

Evidence: native updates require finishing jobs, closing the app, installing
and restarting the user service manually. The launcher is not D-Bus activatable;
the offline view is the service-recovery entry point. Flatpak intentionally has
no unattended service.

Fix: add an Agent status section distinguishing not installed, stopped,
starting, unavailable and safe mode. Offer restart only when idle and keep
automatic startup an explicit choice. Put update interruption guidance in the
app as well as the README.

Acceptance: a user can identify the service state and safely recover; restart
is unavailable during active jobs with an explanation; package upgrade, removal
and Flatpak reopen preserve expected pair and archive behavior.

Session 11: open PR 351 detects an agent from another version and offers Restart
agent. It warns that running syncs stop and continue afterwards, but doesn't
block the restart. The restart needs a check on an installed package.

### LIN-08-14: Keep pairing decisions stable while polling

usability and security communication — nice-to-have

Evidence: the Devices dialog rebuilds its body on status changes and waits up
to two seconds for an action while polling (`linux/src/devices.rs`). A user
reading the six-digit code can miss that action window. Pending requests and
paired-device sections have similar visual weight. The command channel holds
one action during the status/shares fetch, and `command` ignores a failed
`try_send`, so a click can disappear without feedback.

Fix: preserve the pending section across unrelated refreshes, keep code and
decisions together, and allow more time while the user interacts. A polling
timeout must never reject a pairing request.

Acceptance: reading for more than two seconds does not lose a pending request;
the code comparison remains visible and keyboard reachable; long device names
do not hide Pair or Forget. Delay the fetch, activate twice, expire a pending
pairing and close during folder selection. Verify one visible outcome per
accepted command, no action on a different device and no orphaned prompt.
Disable the relevant control when a command queues and revalidate its target
on receipt.

### LIN-08-15: Offer a usable path for non-UTF-8 pairs

bugs and internationalization — nice-to-have

Evidence: Linux displays escaped non-UTF-8 paths but refuses to open their pair
in the editor and redirects to the CLI. The engine preserves the bytes; this is
a documented editor limitation, not evidence of data loss.

Fix: add byte-preserving fields with separate display escaping, or explain the
limitation before editing and offer a copyable CLI command.

Acceptance: a synthetic non-UTF-8 pair opens without altering stored bytes or
provides a usable migration path rather than a dead-end error.

### LIN-08-16: Measure GTK responsiveness with synthetic large jobs

performance and release readiness — important

Evidence: `linux/smoke.sh` checks correctness at 1280x900 and the test resizes
to 380x580, but neither measures frame time or a long-running operation. Shared
engine microbenchmarks do not qualify GTK.

Fix: add a deterministic synthetic-response benchmark for 100, 1,000 and
10,000 visible rows, delayed page loads and frequent progress updates. Record
input latency, frame gaps, main-context iterations, RSS, hardware and build SHA.

Acceptance: retain before/after measurements for LIN-08-01 and LIN-08-02; no
dropped input during a 10-second simulated slow operation; report measurements
instead of inferring speed from code.

### LIN-08-17: Restrained Linux visual signature and recovery affordance

novel, delightful, or quirky ideas worth trying — nice-to-have

Status: partial delivery in open PR 367. The no-pair detail now shows a
first-run guide with steps for turning on the agent, creating a pair and
previewing then syncing.

Evidence: the empty state and completion already have clear actions and a
result summary. There is no durable visual identity beyond the app icon and
standard libadwaita styling.

Optional ideas: use a restrained two-page fold motif only in empty/completion
states; show a compact `Photos → NAS` route derived from the real pair; add a
Browse archive affordance only when a run archived or replaced files. Do not
animate while idle. A completion settle belongs with STEP-completion's
Reduce-Motion contract, and Copy receipt belongs with SOL26-21; templates and
dropped-file dry runs remain MUSE-06g and MIMO-25c rather than duplicate Linux
entries.

Acceptance: every flourish communicates identity, direction or a real recovery
path; reduced motion removes animation without losing content; no decorative
telemetry or second success surface competes with the result.

Session 11: open PR 349 adds the result row that this affordance would join.

Session 01: open PR 403 adds **View archived files** to the result bar only
when the run archived or recovered files, or an undo moved created files to
its archive. Runs that only replaced files get nothing until LIN-01-01.

### LIN-08-18: Name-clash conflict rows give no actionable guidance

bugs and usability — nice-to-have

Evidence: for `SyncAction::Conflict` with `SyncConflict::NameClash`, the choice
list is empty so the row shows no menu, and the description only says
"Name conflict · Rename one of these files" (`linux/src/preview.rs`).

Fix: keep the row without a choice menu: the service rejects any choice for a
name clash. Add a hint in the detail, for example "Name clashes need a
rename in one folder; preview again after renaming."

Acceptance: a preview containing a name clash shows the hint; the row still
offers no Keep/Skip options.

### LIN-08-19: The editor does not detect identical or nested folders before Save

general issues — medium

Evidence: the folder rows are plain entry rows, and `Fields::draft` only parses
the roots with `PairRoot::from_bytes`; the identical/overlap checks run later
in the engine's pair validation, so an invalid pair is discovered only after
Save and then through a warning dialog (`linux/src/editor.rs`).

Fix: compare the two roots locally for equality and containment (reuse the
engine's pair validation where it is exposed) and show a live warning next to
the folder rows, in the same style as the existing SFTP trust notice.

Acceptance: picking the same folder twice (or a nested one) shows a warning
before Save; the engine warning remains as a backstop.

### LIN-08-20: The editor validates the schedule time only on Save

general issues — nice-to-have

Evidence: the schedule row parses its time only in `Fields::draft` at save time,
so an invalid value in the "Local time (HH:MM)" row surfaces only after
clicking Save, in the bottom problem label (`linux/src/editor.rs`).

Fix: validate the time row when its text changes to a complete-but-invalid
value or when the row loses focus, and show an inline error; keep the
save-time check.

Acceptance: typing an invalid time in that row shows an inline error
without saving; the existing parse_time tests still pass.

### LIN-08-21: An idle window reloads the whole catalog about every five seconds

performance — medium

Evidence: the poll loop sleeps in 350 ms steps and breaks only when a job is
working or the window hides; `poll` calls `load` when nothing is working, and
`load` fetches agent status, automation status, every pair (paged) and the
selected pair's sync status (`linux/src/main.rs`).

Fix: adaptive cadence (short while a job works, much longer when idle) or
event-driven refresh. At minimum do not refetch all pairs when only the
selected pair's status changed.

Acceptance: with nothing running, the idle cadence is at least an order of
magnitude longer than while a job works; no UI churn from equal snapshots.

### LIN-08-22: The "Only conflicts" toggle is hidden when every listed item is a conflict, and the filtered scope is not stated

visual/layout and aesthetics — low

Evidence: the checkbox is added only when
`counts.conflicts > 0 && counts.conflicts < total` (`linux/src/preview.rs`).

Fix: show the toggle whenever `counts.conflicts > 0`; make its label state the
result, for example "Only conflicts (3 of 7)".

Acceptance: a plan with only conflicts shows the toggle; enabling it shows
only the conflict rows and the count says so.

Session 11: open PR 352 replaces the toggle with a filter that shows a count for
each kind. It stays hidden when a plan has only one kind.

Session 10 alternative: open PR 362, final `4c130f5`, uses a counted DropDown
with All changes, a Clear filter action and an explicit empty-result row.
Aggregate CI passed and the latest review had zero actionable findings. It keeps
the filter visible with All changes even when only one kind exists. Reconcile
with PR 352. Every kind across page boundaries, zero results and the 380px
interaction still need explicit acceptance coverage.

### LIN-08-23: Sidebar rows show only the mode or "Paused"

visual/layout and aesthetics — low

Evidence: `show_sidebar` sets the row subtitle to the mode or "Paused"
(`linux/src/main.rs`).

Fix: derive a short status word from the pair's automation and the selected
pair's status (working / preview pending / needs review) and show it in the
subtitle or as a status glyph.

Acceptance: a working pair's row shows a working state without breaking the
existing mode text.

Session 11: open PR 350 implements this for every pair.

### LIN-08-24: No search or filter for the pair list

missing features — medium

Evidence: `show_sidebar` appends one row per pair with no filter control
(`linux/src/main.rs`).

Fix: add a search entry at the top of the sidebar list and filter rows by
name (case-insensitive substring); show "No pairs match" with a clear
action.

Acceptance: typing a name filters the list; clearing restores all.

### LIN-08-25: No drag and drop of folders onto the window to create a pair

missing features — medium

Evidence: the macOS main window accepts dropping two folders
(`apple/Foldover/Views/MainView.swift`); the Linux window has no drag-drop
handlers.

Fix: add GTK drag-drop handlers on the window accepting folder URIs, then
open the pair editor with the picked roots.

Acceptance: dropping two folders onto an empty detail creates a pair.

Session 11: open PR 356 implements this. Tested through the drop signal only; a
real drag from a file manager is still to be checked.

### LIN-08-26: No "Sync all" command

missing features — medium

Evidence: the macOS app has a Sync All command; the Linux UI has no aggregate
command.

Fix: add a "Sync all" action (sidebar menu or header) that starts the runnable
pairs, with aggregate progress.

Acceptance: Sync all starts every runnable pair and shows aggregate progress.

### LIN-08-27: Exclusion patterns have no tester

missing features — medium

Evidence: the "Exclude files" control is a free-text TextView with a one-line
description (`linux/src/editor.rs`).

Fix: add a "Try a path" control that matches a sample path with the engine
matcher and reports the result.

Acceptance: a sample path shows whether the pattern excludes it.

## Linux desktop review, session 11, 2027-01-02

Baseline: `eba03750`. This pass built the GTK app on Ubuntu 24.04 (arm64,
GTK 4.14, libadwaita 1.5) and drove it under Xvfb with synthetic pairs, in
light and dark style at 1000 and 400 pixels. It concentrated on preview
accuracy, conflict decisions and safe syncs. Wayland, screen readers, large
text and an installed systemd user service were not tested.

The findings below are implemented in open PRs and were not merged when this
was written. Check the PRs before working on any of these areas.

| PR | What it changes |
|---|---|
| 345 | Conflict choices show on their rows; one Update preview covers any number of choices. Before, a choice had no visible effect and the next sync stopped for approval again |
| 346 | Preview items carry what each folder holds (local protocol 26). Linux says which side deleted a file, whether a copy replaces something, and names choices by effect. "Keep B" used to archive a file that existed only in A |
| 347 | Warning and red confirmation for removals the agent flags as large, with their share of the folder |
| 348 | Running jobs update in place, with speed and time left; changes in other pairs no longer reset an open review. Overlaps PRs 334 and 359; merge one of the three |
| 349 | Result row with Undo and nonzero counts; Undo after move-only syncs; truncated failure lists say how many are missing |
| 350 | Sidebar status for every pair |
| 351 | Restart agent after an update; a silent agent keeps the page under a stale banner. Delivers part of LIN-08-09 and LIN-08-13; PR 368 also changes the offline page |
| 352 | Filter a preview by kind of change, with counts |
| 353 | Remove pair was white on white in the pair menu |
| 355 | Full sentences for what each mode copies, keeps and archives |
| 356 | Drop one or two folders on the window to start a pair |

Builds, tests and documentation checks passed in CI for all of them. The
automated review of 345 and 348 failed twice with HTTP 429, so those two are
unreviewed and show a failed review check. The restart in 351 and a real drag
in 356 were not exercised.

Most of these touch `linux/src/preview.rs` and add steps to the same GTK smoke
test, so they conflict: 345 to 349 and 352 with most of each other, 350 with 348
and 352, and 351 with 352. 353, 355 and 356 conflict only in the test and
changelog. When 345 and 346 are both in, the outcome text on a decided row
(`Choice::outcome`) should use 346's effect names: "You chose folder A’s
version" is wrong for a side that holds nothing.

### LX11-27: Say when a folder is too large to watch

bugs, important

Evidence: measured with 2,101 folders and **When files change**. With
`fs.inotify.max_user_watches` at 1,000, a new file was still not synced after
18 seconds; with the default limit it was. The agent wrote nothing to its log
and the window showed no sign. `Scheduler::watch` in
`crates/foldover-service/src/schedule.rs` keeps the failed pair in
`unwatchable`, drops the error and relies on the hourly check. Retrying every
five seconds is not a performance problem: 2 CPU ticks (10 ms each) in 8 seconds.

Fix: keep the watch error per pair, log it once, and expose it with the pair's
status. Explain on Linux that changes are noticed hourly, and name the setting
to raise. Distinguish the limit from an unmounted folder, which also lands in
`unwatchable`.

Acceptance: in an isolated VM with a low limit, the pair says that changes are
checked hourly and why; raising the limit clears the notice on the next tick and
counts the pair as changed; an unmounted disk keeps its own message.

### LX11-15: Count changes per direction

usability, important

Evidence: `SyncCounts` has one total per kind, so the summary says "15 to copy"
for a two-way pair whether files go to A, to B or both. Someone who expects
nothing to change in A can only find out by reading every row.

Fix: add per-side counts for copies, moves, updates and archives to
`SyncCounts`, filled in `preview()` in `crates/foldover-service/src/sync.rs`.
Show them as "12 to B, 3 to A" and use them in the confirmation.

Acceptance: a plan with changes in both directions beyond the first page reports
exact counts per side; a one-way pair doesn't mention the source; the totals
still match.

### LX11-17: Decide many conflicts at once

missing features, nice-to-have

Evidence: with PR 345, several choices cost one scan, but each still takes a
dialog. `sync.resolve` accepts one path per request.

Fix: select several conflicts and choose Keep A, Keep B or Skip once for all of
them, in one token-bound request that reports the paths it could not record. Show
the number of files before applying. Share the request with the Mac selection
work described under F-03 (MIMO-27).

Acceptance: settle 200 synthetic conflicts with one decision and one scan; a
file changed meanwhile is reported and stays in conflict; type mismatches and
name clashes can't be included.

### LX11-35: Conflict triage with the keyboard

novel, delightful, or quirky ideas worth trying, nice-to-have

Evidence: working through conflicts means aiming for Resolve, a dialog and a
button for each file.

Fix: after PR 345, offer a mode that shows one conflict at a time with what each
folder holds. Use one key each for A, B, both, skip and back, show how many are
left, and end in Update preview. SOL-13's sizes and dates belong on the same
page.

Acceptance: settle ten conflicts without the pointer; going back is possible
until a choice is recorded; text stays readable at 380 pixels and in large text.

### LX11-18: Make invisible characters in names visible

bugs, nice-to-have

Evidence: `path()` in `linux/src/widgets.rs` escapes control characters and
bidirectional overrides and isolates. It passes U+200E, U+200F, U+061C,
zero-width characters and U+FEFF, so two different files can look the same in a
conflict or a confirmation.

Fix: escape the remaining default-ignorable format characters. Keep U+200C and
U+200D where they join letters or emoji, because Persian, Indic scripts and emoji
need them.

Acceptance: `a\u{200b}b` and `ab` look different; emoji sequences and Persian
names with U+200C stay readable; actions still use the raw bytes.

### LX11-24: Start at login from the app

missing features, nice-to-have

Evidence: the README asks for `systemctl --user enable --now foldoverd.service`.
Without it, schedules stop after the next login and nothing says so.

Fix: add a switch in the main menu or a preferences dialog, backed by functions
beside `start_user_agent` in `foldover-os`. Read the actual unit state. Suggest it
once when someone saves a scheduled pair while it is off. Leave it out of the
Flatpak. LIN-08-13 covers the rest of the service status.

Acceptance: the switch matches `systemctl --user is-enabled` after changes from
outside; a failure leaves it at the real state with the reason; nothing enables
the service without a click.

### LX11-25: Respect power saver and metered networks on Linux

missing features, nice-to-have

Evidence: `power_mode` and `network_cost` in `crates/foldover-os/src/lib.rs`
return Normal and Unrestricted on Linux, so automatic syncs run on a phone
hotspot and with power saver on. The policy and its settings already exist for
macOS (ADR 0036).

Fix: read NetworkManager's `Metered` property and the active profile of
power-profiles-daemon over D-Bus, and treat a missing service as no restriction.
Show the reason an automatic sync waits (`AutomationStatus.held_by`).

Acceptance: with mocked D-Bus services, a metered network holds only pairs that
use the network; manual syncs still run; systems without these services behave as
today.

### LX11-28: Show the first page of a preview without a second request

performance problems, stuttering, and jank, nice-to-have

Evidence: a preview status already contains the first items, up to 100, but
`Window::changes` requests the first page again. A spinner flashes each time the
page is built. PR 335 caches pages that were loaded before, not this first one.

Fix: seed the unfiltered first page from `SyncPreview.items` and continue after
its last path. Failures share the 100-item limit, so the first page can be
shorter.

Acceptance: opening a preview issues no `sync.items` request; the next page
starts right after the last seeded item, also when failures shortened the page.

### LX11-30: Name what failed in error dialogs

usability, nice-to-have

Evidence: `error()` in `linux/src/widgets.rs` titles every dialog "Foldover".
The body is often just the agent's message, without the action it belongs to.

Fix: pass the failed action, for example "Couldn’t put the file back", and keep
the reason as the body.

Acceptance: every call names its action; an unknown outcome, such as a timeout,
does not claim that the action failed.

### SOL-04: Searching a preview searches only downloaded rows

missing features — important

What this is: The toolbar offers path search over a preview.

Problem: `PairSyncViewModel.swift:386-449` filters locally; the
protocol's first response contains at most 100 items
(`crates/foldover-proto/src/local/sync.rs:14-16`). A matching path later
in a large plan can yield an empty search until Show More is clicked
repeatedly. Existing pagination is useful, but it does not make search
complete.

Suggested fix: Add path filtering to token-bound server paging. Say how many
results are loaded and retain a clear search scope in the interim.

If skipped: Users can mistake an unseen destructive change for a
change that does not exist.

Acceptance: Find a match beyond row 10,000 without downloading the
preceding rows; stale review tokens still fail closed.

Related shipped work: PR 160 (`sync ID --changes`) pages the full
preview over the CLI; server-side filtered search remains open.

Mimo addendum: until search reaches the whole plan, the empty
state should not claim "No Matching Changes" while unloaded pages
remain; say the search covers the changes loaded so far.

Merged SOL26-12: Current source: `apple/Foldover/ViewModels/PairSyncViewModel.swift:618` and `Views/FoldSheet.swift:525`. Hidden-row counts disclose part of the scope; the empty search result still needs that context. Effort: one day.

Linux evidence 2027-01-02: `linux/src/preview.rs` has paging and an Only
conflicts filter but no path search. See LIN-08-06 for the shared acceptance
case and keyboard follow-up.

### SOL-05: Large-file progress looks frozen

performance problems, stuttering, and jank — important

What this is: Progress counts committed operations and their bytes.

Problem: `crates/foldover-engine/src/run/copies.rs:166-175` reports
copied bytes when a whole file lands. `PairSyncViewModel.swift:305-330`
displays that count. One 20 GB transfer can show no byte progress for
minutes; no throughput or reliable remaining-time estimate is exposed.

Suggested fix: Report bytes in flight through the endpoint abstraction,
separately from committed bytes. Throttle publication, show the current
file, and estimate remaining time only after enough stable samples.

If skipped: Normal transfers resemble hangs and invite cancellation.

Acceptance: A throttled large file advances while being copied;
retries do not double-count, and cancellation remains responsive.
Add a percentage caption and an explicit accessibility value to the
existing progress bar as a small interim improvement.

Related shipped work: PR 164 adds the cumulative copy rate
(`SyncProgress.rate`) and an `N MB/s · about T left` status segment,
hidden while the job waits on another Mac. In-flight per-file byte
progress remains open. The consolidation retains 169's unit promotion,
duration formatting and tests over 164's agent-owned clock.

Related optional ideas (MUSE-06c, MIMO-25a): a menu-bar progress ring or a filling arrow can reuse reliable byte progress after in-flight bytes exist; avoid adding another unverified progress clock.

Linux evidence 2027-01-02: open PR 334 shows the existing measured rate and a
rounded estimate in the GTK client and updates progress widgets in place. It
does not add in-flight per-file bytes; the main finding above remains open.

Session 10 alternative: open PR 361, final `02f47a4`, shows aggregate rate and
an estimate using saturating remaining-byte arithmetic, with zero-rate and
completed-byte guards and formatter tests. Aggregate CI passed and the latest
review had zero actionable findings. It leaves whole-view rebuilds and in-flight
per-file bytes unchanged. Reconcile with PRs 334, 359, 373 and 348.

Session 07: none of those five adds a percentage caption or an explicit
accessible value to the bar. Add both to whichever lands, and leave a scan
without an invented percentage, as PR 334 does.

### SOL-06: Profile cached preview rendering at scale

performance problems, stuttering, and jank — important

Implemented: PR 178 caches rows across renders by store revision,
including state, pages and kind filters. Search filters cached rows.

Acceptance: Profile 10k, 100k and 200k loaded rows on macOS; typing
and selection must avoid repeated full presentation rebuilds and meet
PLAN.md's interaction budgets.

Merged SOL26-08: Current source: `apple/Foldover/Views/FoldSheet.swift:153-155,192` and `ViewModels/PairSyncViewModel.swift:490`. FoldLine mapping and grouped entries remain outside the row cache. Native jank is unmeasured. Effort: half a day.

Additional evidence (fifth pass): `PairSyncViewModel.swift:618-621` still filters loaded rows on each keystroke. Profile selection and typing before adding filtered-result caching or a debounce. The fold also maps and groups presentation collections after row formatting has been cached. No native frame-time regression has been measured.

Suggested fix: profile the retained acceptance sizes, including the fold's
mapping/grouping and search/selection paths. Cache by row revision only where
measurements show material repeated work. If search is the measured bottleneck,
cache results by `(searchText, rowsRevision)` or debounce input by roughly 100
milliseconds, then verify typing against at least 10,000 loaded rows.

Linux evidence 2027-01-02: open PRs 334 and 335 remove whole-page rebuilds on
progress ticks and add generation-checked, bounded page caching. GTK frame time
is still unmeasured; LIN-08-16 retains that qualification work.

### SOL-07: Pair-local copy limits do not protect a shared disk

performance problems, stuttering, and jank — important

What this is: Copies have sensible concurrency within one pair.

Problem: The documented limit is per pair, not per physical device
(`docs/guide/limitations.md:97-108`). Several independent pairs on one
spinning disk or NAS multiply workers and can turn sequential I/O into
seeks and queueing. This is a known limitation.

Suggested fix: Budget workers by held volume/device identity, with a
conservative fallback for unknown devices. Keep pair bandwidth limits
separate and cancellation-aware.

If skipped: Sync All can make each job slower and the Mac less
responsive even though each pair stays within its own limit.

Acceptance: Two HDD-backed pairs share the disk's worker count;
independent disks still run concurrently. Benchmark total completion
time and foreground latency.

Related shipped work: PR 161 (`sync --all`) already caps CLI fan-out
at four concurrent pair jobs; the per-device worker budgeting it
approximates remains engine work.

### SOL-08: Retained archive runs eventually disappear from browsing

missing features — important

What this is: Endpoint archives retain versions for 30 days.

Problem: `crates/foldover-service/src/archive.rs:27-42` truncates
runs to `ARCHIVE_RUN_LIMIT` (1000) and exposes only `more`; there is no
run cursor. Frequently changing pairs can retain older versions that
the app cannot reach. The UI admits older runs are omitted.

Suggested fix: Cursor-page run history, preserving newest-first ordering;
bind cursors to the pair revision, add a Load Older action and offer date
narrowing without loading every run into the app.

If skipped: Users cannot browse all versions that retention promises
are still present.

Acceptance: Reach a version older than the first 1000 runs through
both app and CLI; additions during paging must not duplicate rows.

Linux evidence 2027-01-02: `linux/src/history.rs` discloses the recent-run cap
but offers neither date narrowing nor an older-run cursor. LIN-08-08 retains
the UI acceptance steps.

Merged SOL26-13: Current source: `crates/foldover-service/src/archive.rs:33-34` and `apple/Foldover/ViewModels/ArchiveViewModel.swift:92`. The 1,000-run cap has a more flag and no run cursor. Effort: one day.

PR 211 pages archived items while restoring one run. It does not page the
archive-run list and therefore does not make older runs browseable.

### SOL-09: Background failures need an app-independent signal

missing features — important

What this is: Sync keeps running when the app quits.

Problem: Failure notifications are delivered by the app; with it
closed, stopped automatic runs do not alert anyone
(`docs/guide/limitations.md:38-41`). This is documented, but undermines
the background-agent workflow.

Suggested fix: Persist attention events in the agent and deliver them through
the existing native notification boundary with explicit permission.
Coalesce repeats and preserve events until acknowledged.

If skipped: A scheduled backup can remain stopped unnoticed.

Acceptance: Quit the app, cause a scheduled failure, and receive one
actionable alert. Restarting must not duplicate an acknowledged alert.

Linux evidence 2027-01-02: the native user service can keep jobs running after
the window closes, but `linux/src` has no notification boundary. Failures,
approval requests and recovered interrupted runs are visible only in the app.

Session 11: a notification from the GTK app would reach people only while its
window is open. For unattended failures and approval requests the agent has to send
it through `org.freedesktop.Notifications`, and open the pair when it is clicked.

### SOL-10: Recovery needs error details, not only a failure count

usability — important

What this is: The service already returns individual restore
failures with paths and messages.

Problem: `CoreArchiveClient.putBackAll` reduces the response to
`RunRestore.failures: UInt64` (`ArchiveStore.swift:33-39, 70-72`). Users
learn that files stayed archived but cannot see why or retry just those
failures from that result.

Suggested fix: Preserve the bounded failure list and total count through the
store. Show failed items with actionable causes and retry selection.

If skipped: Permission, disconnected-folder and name-collision
problems all look like the same unexplained count.

Acceptance: A mixed restore names each returned failure, retains
the total when truncated, and never labels a partial result successful.

Merged SOL26-14: Current source: `apple/Foldover/Stores/ArchiveStore.swift:39-43,75-77`. The store keeps only the failure count while the agent returns bounded paths/messages. Effort: half a day.

Session 01: open PR 343 lists the first failures of a whole-run restore with
their paths and reasons in the GTK client and keeps the total when
truncated. The Mac store is unchanged.

### SOL-11: Qualify real storage and UI performance before broad trust

general issues — important

What this is: The project has simulations, filesystem image tests
and five Rust microbenchmarks.

Problem: They do not establish real NAS throughput, end-to-end
million-file memory, 200k-row UI smoothness, agent idle power, or write
fidelity on physical foreign filesystems. These gaps are acknowledged
in `docs/guide/limitations.md` and `docs/hardware-validation.md`.

Suggested fix: Execute the existing hardware checklist and add retained
measurements for the missing PLAN.md section 5.3 budgets. Include cold
and warm runs, sleep/wake, low free space and disconnected volumes.

If skipped: Passing synthetic tests can be mistaken for verified
performance and recovery on a user's actual disks.

Acceptance: Record hardware, dataset, build SHA, measurements and
failures. The owner retains release and hands-on VoiceOver decisions.

Historical measurement context for SOL-11: the original Linux review at
`8fb2405` passed cargo xtask ci and five microbenchmarks: scan 10k files
620.8 ms, hash 64 MiB 17.7 ms, plan 100k entries 114.6 ms, DB commit 100k
254.5 ms, DB read 100k 76.3 ms. These are dated host measurements, not proof
of NAS throughput, app frame time or current native-driver behavior. Prior
single-occurrence failures in peer metadata scanning and installed-agent
registration warrant stabilization if they recur; neither was established as
a defect in the shipped improvements.

Merged PR 212 adds measurements from an M4 Max Mac Studio and internal APFS
for the ADR 0046 snapshot, archive, polling and relayed-SFTP changes. The host
was heavily shared, and the record explicitly does not qualify a physical NAS
or real WAN. On the same review host, one busy-host run also missed the
Linux-calibrated hash and 10,000-file scan budgets, 114 ms against 60 ms and
1,790 ms against 1,000 ms respectively. That sample identifies a qualification
gap, not a stable regression. The P6 matrix still lacks retained release
evidence for OpenSSH SFTP, a physical spinning disk, and Samba both with and
without `vfs_fruit`.

The retained checklist should automate Samba with and without `vfs_fruit`, NFS
and OpenSSH where practical, and record the physical SFTP and HDD cases for
each release candidate without weakening product budgets from one noisy run.

Linux evidence 2027-01-02: the GTK smoke test covers correctness and narrow/wide
layout, not frame time, long jobs, VoiceOver or rendered contrast. The review
host could not run GTK. Linux CI package-install and Xvfb results must be recorded
per build; LIN-08-16 defines the missing responsiveness measurement.

### F-01: `pairs update` re-asks for everything to change one option

usability — important

What this is: Updating a pair requires re-supplying NAME LEFT RIGHT
MODE positionally even to toggle `--schedule`.

Problem: `crates/foldover-cli/src/main.rs` `pairs update` treats
roots as required positionals; they print as JSON byte arrays in `pairs
show` output, so a one-flag change means copying opaque bytes.

Suggested fix: Add `pairs set ID REVISION [OPTION VALUE]...` that fetches the
pair, applies named option overrides and calls `update_pair`; reuse the
existing option parser.

Acceptance: `pairs set ID R --schedule changes` keeps every other
option; a stale revision is still refused.

### SOL-23: Many failed or unavailable paths multiply per-row work

performance problems, stuttering, and jank — important

Evidence: `run.rs:1574-1576` linearly searches failed ancestors per
operation; `plan.rs:317-331` searches all skip roots per row;
`run/undo.rs:237-278` repeatedly normalizes unavailable and unstable
paths for every journal entry. Endpoint observation filtering has the
same entries-times-unavailable shape in `local.rs`, `sftp.rs` and
`remote.rs`.

Impact: Thousands of unreadable paths in a 100k-file tree can turn
degraded but otherwise safe syncs or Undo into prolonged CPU work.

Suggested fix: Precompute canonical protected-root indexes once per phase.
Test the path's own ancestors against the index, or maintain a minimal
prefix-free root set. A single greatest lexical predecessor is unsafe:
an unrelated sibling can hide an earlier matching ancestor.

Acceptance: Compare indexed decisions against the existing linear
reference on generated trees, including `a`, `a-`, `a/z`, deep paths,
Unicode aliases, unreadable parents and readable siblings. Benchmark
100k entries with thousands of protected roots and cancellation.

Merged SOL26-07: Current source: `crates/foldover-engine/src/plan.rs:320` scans prior skipped roots per row. The quadratic shape is confirmed; no latency was measured. Effort: two hours.

Partial delivery: PR 185 indexes unavailable subtrees during local observation, and d5fa08f reduces protected-state ancestor traversal. Retain this finding for remaining per-row skip, failed-path and Undo normalization work; do not reimplement the shipped local observation index.

### SOL-27: Deleted pairs keep their loaded preview state in memory

general issues — important

Evidence: `MainViewModel.removePair` removes configuration but
`SyncStore` keeps its per-pair states, listings, histories and searches.

Impact: Repeated create/review/remove cycles retain potentially
large listings throughout a long-running menu-bar app session. Random
pair IDs make ID reuse an unsuitable basis for claiming a separate bug.

Suggested fix: Prune per-pair data against each authoritative catalog refresh.
Invalidate outstanding read/paging tickets so removed state cannot be
reintroduced by a delayed response.

Mimo addendum: the agent leaks the same way: `foldover-service/
src/sync.rs:169` keeps `jobs`, `skips` and `mutating` entries after
`PAIR_REMOVE`, so `status()` and `items()` keep answering for a
deleted id. Prune both sides. `MainViewModel.changeSelections` and
the `SyncStore` search/decline maps have the same shape.

Acceptance: Remove a pair with loaded pages and an outstanding
request; its state stays forgotten after that request completes.

### MUSE-02: WorkProgress equality is a tautology

general issues — important

Evidence: `apple/Foldover/Stores/SyncStore.swift` `WorkProgress.==
always returns true`, with a comment that equal-looking working states
must not look like new results.

Impact: Harmless under `@Observable` rendering today, but any
future `onChange(of:)` on a state embedding progress will never fire.
The comment documents intent; the type still lies.

Suggested fix: Prefer explicit progress events or a dedicated equality
that ignores counters but compares `waitingFor`/job identity; document
whichever contract stays.

Acceptance: A regression test shows a job-level transition (idle →
working, waiting → copying) is observable and a pure counter tick is
not.

### MIMO-06: Undo can panic on edge-case and corrupt entries

bugs — important

Evidence: `crates/foldover-engine/src/run/undo.rs:243,256,271`
`expect("a name key is a valid path")` after `name_key`, which
lowercases and can grow a path past `SyncPath`'s byte limit (e.g.
`İ`), and on malformed stored rows.

Impact: Undo of a run touching such names panics the job; the
`catch_unwind` keeps the agent alive but the undo fails. Undo's
reporting also counts a folder restored `Beside` as unrestored
(`undo.rs:171`, `205-217`).

Suggested fix: Return the existing soft errors instead of panicking; count
`Placed::Beside` restores as refilling their parent.

Acceptance: Journal entries near the name limit and with bad bytes
produce skipped rows in `not_undone`, never a panic.

Review 2026-11-10: no trigger was found for the panic. `SyncPath` has no
byte limit, journal rows are validated into `SyncPath` when read, and
`name_key` (lower-casing and NFC) cannot produce a separator, a NUL or
a `.` or `..` component. The `Beside` reporting claim was not checked.

### MIMO-08: Per-file fsyncs dominate many-small-file runs

performance problems, stuttering, and jank — important

Evidence: `crates/foldover-fs/src/root/write.rs` syncs the file
and one or two directories per placement and per removal, at both
durability levels (sites listed in the ADR 0019 area).

Impact: A run over N files in one folder costs ~2N+ fsyncs; on
spinning disks and shares this, not copying, is the wall time.

Suggested fix: Batch directory syncs per run or per commit batch under
`Durability::Standard`; keep per-op syncs under `Full`. Respect
ADR 0019's durability contract and staged-write recovery.

Acceptance: Equal safety under injected crashes at batch
boundaries; benchmark 10k small files before and after.

### MIMO-10: Each review choice re-runs the whole preview

performance problems, stuttering, and jank — important

Evidence: `apple/Foldover/Stores/SyncStore.swift` `choose` follows
every Skip Once / Keep A / Keep B / Keep Both with `preview(id)`.

Impact: Ten decisions on a 100k-entry plan cost ten full rescans,
each with only "Resolving…" to look at; reviewing a plan feels slow in
exactly the moment the product promises responsiveness.

Suggested fix: Either batch choices (multi-select, MIMO-27) and preview
once, or refresh incrementally and show the re-scan's counters.

Acceptance: Resolving several conflicts on a large plan performs
at most one preview per batch and shows progress while it runs.

Linux evidence, session 11: open PR 345 remembers the choices of the current
review, shows them on the rows and scans once for all of them. The Mac app still
scans after each choice and could use the same flow.

Session 10 alternative: open PR 336, final `32058d5`, takes the simpler path of
starting a fresh preview after each Keep, Keep both or Skip once. The corrected
test-only revision failed at the fresh-token/count wait before the fix; the
final revision passed aggregate CI and had zero actionable review findings.
Reconcile it with PR 345's batched choices rather than merging both blindly.
Inject a refresh failure after a saved choice: the UI must distinguish the saved
choice from the failed refresh, and the old token must not approve the old plan.

### MIMO-11: Status is polled; the agent's events are unused

performance problems, stuttering, and jank — important

Evidence: The agent publishes `scanProgress`, `opDone`,
`runFinished` and friends (PLAN.md §4.3), but the UniFFI surface is
request/response: `SyncStore` polls working pairs every 500 ms,
`MainViewModel.monitor` reads every pair every 15 s, `MacToMacStore`
polls two RPCs per second while its tab is open, and jobs the agent
starts (scheduled, on-change) update only on the 15 s tick
(`SyncStore.swift:598`), so their progress looks frozen between ticks.

Suggested fix: Either carry the event stream through UniFFI (callback
interface, batched) or make polling adaptive: fast for app-started
jobs, slower for agent-started ones, backoff when idle.

Acceptance: An agent-started sync updates the app at sub-second
cadence while it copies; an idle app polls no pair more than once a
minute.

Partial delivery: PR 195 makes catalog-wide status reads concurrent. Polling transport, idle wakeups and the time before an agent-started job is first noticed remain distinct work. Confirm the current follow-up polling behavior before retaining the historical claim that a working job only updates every 15 seconds.

### SOL2-17: Run history collides at millisecond resolution

general issues — nice-to-have

`crates/foldover-db/src/database.rs:128-145` keys `run_history` by
`(pair_id, started_ms)`, and `database/history.rs:45-79` records rows with
`INSERT OR REPLACE`. Two runs that begin within one millisecond replace one
another. A backward clock step can also sort a new row behind the retained 100
and remove it, weakening the audit trail. PR 216 gives archive and journal run
scopes unique names but does not change this history schema.

Suggested fix: migrate history to a monotonic insertion or unique run
identifier as its key and order, retaining wall time only for display. Test
same-millisecond starts and a backward clock step across the retention limit.

### SOL2-18: Cancelling an unknown pair reports success

general issues — nice-to-have

`foldover sync UUID --cancel` prints success and exits zero for any
syntactically valid but unknown UUID. The responsive job service accepts the
cancel request without an authoritative pair lookup, so automation cannot
distinguish a typo or deleted pair from a stopped job.

Suggested fix: retain or query the authoritative pair-ID set at the job
service boundary and return `PAIR_NOT_FOUND` for unknown IDs. Cover an
existing idle pair, a running pair and an unknown pair in the CLI regression.

### F-02: CLI JSON output prints paths as byte arrays

usability — nice-to-have

What this is: Every item line prints `"path":[104,101,…]`, exact
for any encoding, unreadable for people.

Suggested fix: A `--text` flag rendering UTF-8 paths as strings (arrays stay
for non-UTF-8) across preview items, archive items and history output.
Medium surface; cosmetic gain.

Acceptance: `sync ID --changes --text` prints quoted paths; a
non-UTF-8 name still round-trips through the array form.

### F-03: Export or copy the change list

missing features — nice-to-have

What this is: Preview results cannot leave the app: no Copy for
multi-selection, no CSV/JSON export.

Suggested fix: A "Copy Paths" context command and/or File › Export; small
Swift-side add on the same store boundary.

Acceptance: A filtered selection copies its paths; export writes a
parseable file the UI tour can screenshot.

Mimo addendum: the change table is single-selection today
(`Table(rows, selection: ChangeRow.ID?)` in `PairDetailView.swift`);
multi-select with bulk actions is MIMO-27 and should land with or
before Copy Paths.

Evidence: The table selects one row (`PairDetailView.swift`
`Table(rows, selection: ChangeRow.ID?)`) while its context-menu
closure already takes a set and then acts on `rows.first`; the archive
window selects sets happily. F-03's export assumes a multi-selection
that does not exist yet.

Suggested fix: Set-valued selection; Skip Once / Always Skip / Keep
(conflicts) / Copy Paths over the selection, in one request batch per
action (which also halves MIMO-10's re-preview churn).

Acceptance: Select several rows across kinds and act once; the
inspector reports the selection size; each action remains
review-token-bound.

F-16: a CLI `sync ID --report out.html` could export the same typed preview or result as a static page for an administrator. The current fold workspace selects one change; single-path Edit > Copy exists, but bulk selection and export remain proposals. Preserve review-token binding and batch actions rather than re-previewing once per row.

### F-04: Notify when a run recovers leftovers

novel, delightful, or quirky ideas worth trying — nice-to-have

What this is: `recovered > 0` on a finished run means a previous
run was interrupted; alerts currently cover needsApproval/failed only.

Suggested fix: One coalesced notification for recovered leftovers; opt-in
under the existing permission flow.

Acceptance: An interrupted rerun produces exactly one alert; none
when the app already foregrounds the pair.

### F-06: Verify the Linux service on clean installations

Packaging itself was delivered by PR 331; this entry now correctly retains only
the clean-install lifecycle qualification. LIN-08-13 covers the related in-app
service/update recovery UX.

The earlier headless check covered pair creation through preview, approval
and sync. The remaining question is the installed service lifecycle.

Both `linux/package.sh` and `linux/package-rpm.sh` install
`linux/foldoverd.service`. CI verifies the unit file and the GTK smoke
test starts its own agent. On clean Debian and Fedora sessions, check
that installation leaves automatic startup optional. Choose Start agent,
verify `systemctl --user status foldoverd` and `foldover status` agree
over the default socket, then test login with the service enabled and
disabled.

Session 04: open PR 400 makes both Linux CI jobs install an older package,
upgrade to the current one, remove it and install it again, checking that the
package's files leave and a file in the person's data directory stays. The
service lifecycle above, with an enabled unit and a running agent, is still
untested.

Session 07: open PR 344 makes **Start agent** reload the user's systemd units
before starting `foldoverd.service`, so a unit installed while the user
manager was already running is found on the first try. It was reasoned from
the code and covered by unit tests, not tried on a fresh desktop session;
the check above still has to be run.

### Linux recovery and interaction checks

Source review of the GTK client at `eba03750`. Use synthetic pairs and the
isolated session in `linux/smoke.sh`. The following scenarios need runtime
qualification.

#### Reconcile an uncertain Save before resubmitting

In `linux/src/editor.rs`, a failed `save_pair` re-enables Save. The timeout
message recommends Refresh, but `Window::action` ignores Refresh while the
editor is open. The create RPC sends a draft and the database assigns a
fresh UUID per insert. A lost reply leaves the user unsure whether a new
automatic schedule is already active.

Drop the reply after commit and separately delay commit past the timeout.
Keep the draft visible. Distinguish a failed preflight from an uncertain
write and offer reconciliation inside the editor. For safe replay, evaluate
a request ID persisted atomically with creation. Verify one logical save
produces one pair and one schedule, including after reconnect. Do not
identify a committed request by display name alone.

#### Keep Cancel reachable during fast progress updates (LIN-08-01)

Delivered in open PR 334, commit `847a683`, not merged at consolidation.

`Window::poll` could call `show_pair` every 350 ms with new progress. That
cleared the action strip, recreated Cancel and replaced the scroll view. The
working view now updates labels, fraction and cancel sensitivity in place;
job or pair-context changes still rebuild. Linux also shows the existing
agent-owned copy rate and a rounded estimate only while bytes remain and a
measured rate exists. Scan progress keeps item counts and a spinner without an
invented percentage. Accessibility progress values follow determinate counts.

Formatting and doc checks passed locally. The GTK smoke test checks that
counter-only updates retain the progress-label and scroll-adjustment objects.
Pure tests cover scan, rate warm-up, waiting, completed bytes and rounding.
Linux CI must compile and run them. Press Cancel across a tick and by keyboard,
verify one cancellation, a disabled control while stopping and an accurate
final outcome. Human focus, VoiceOver and long-copy visual checks remain.
GoodPrompt found no actionable issue; its minor indeterminate-bar suggestion
was declined because the spinner and live counts already communicate scanning.

#### Show which archive a restored file came from

`history::Archive::items` titles the last dialog “Archived files” and
confirms a relative path. Carry the folder side, root and run date into
the confirmation. When a collision creates a sibling, show the requested
and actual names together and let the user copy the resulting location.
Use the agent's returned path. Test the same relative filename on both
sides, including a remote root and long names at 380 and 1000 px with
large text. The destination must be identifiable before confirmation
and the existing file must survive.

#### Check device commands across a slow refresh

Consolidated into LIN-08-14 below, including the command-channel failure modes.

In `devices::show`, the command channel holds one action during the status
and shares fetch. `command` ignores a failed `try_send`. Delay that fetch,
activate twice, expire a pending pairing and close during folder selection.
Verify one visible outcome per accepted command, no action on a different
device and no orphaned prompt. If clicks disappear, disable the relevant
controls as soon as a command queues and revalidate the target on receipt.

### F-07: NAS pre-flight capability probing

missing features — nice-to-have

What this is: `pairs check` warns on SFTP roots; the limitations
doc leaves "per-volume capability probing" unimplemented.

Suggested fix: Probe a scratch file, create, statfs, xattr attempt, to
predict xattr/permission/records support before the first sync, and
surface the result in the pair editor.

Acceptance: A capability-weak server reports predicted gaps before
a sync, not as failures during one.

### SOL-12: Qualify the menu bar on physical displays

visual issues and layout problems — nice-to-have

Implemented: The consolidation retains 168's Stop routing and
scaled, scrolling rows, 170's bounded selectable errors, and a list
budget based on the smallest attached display. Default and large-text
UI tests exercise a 44-pair fixture.

Acceptance: Verify short and mixed-height displays, keyboard
access and VoiceOver with the popover on each display.

Suggested fix: run the retained mixed-display, keyboard and VoiceOver acceptance checks before calling the menu bar qualified.

### SOL-13: A conflict inspector that compares both versions

usability — nice-to-have

What this is: Current conflict choices identify Folder A and B but
show little evidence for choosing one.

Problem: `PairInspector.swift:24-38` shows one path and action;
`ChangeRowActions` offers keep-side commands without side-by-side
sizes, dates or content previews.

Suggested fix: Add two compact version cards using actual endpoint names,
size and modification time. Keep Both remains the safe visible choice;
text/image comparison can follow through the same store boundary.

If skipped: Users leave the app to investigate each conflict.

Acceptance: Missing and remote versions are explicit; dates never
imply which version is correct; every choice remains review-token-bound.

Related proposals (MUSE-06, MIMO-25): two-pane local Quick Look and keyboard conflict triage with auto-advance. The fold already supports arrow-key steering, Return confirmation and Space Quick Look; any additional shortcuts must complement that flow. Acceptance: compare actual versions, retain Keep Both and avoid presenting a date as proof that one version is correct.

Linux evidence, session 11: open PR 346 adds each side's kind, or its absence, to
preview items. `EntryVersion` holds only digests, so sizes and times must come from
the observation and need their own fields. For a local folder, Open A and Open B
can hand the file to its default app and need no agent support.

### SOL-14: Quiet theming with a consistent semantic palette

aesthetics and theming — nice-to-have

What this is: Native controls already inherit the system appearance.

Problem: Warning, failure and activity styling is repeated across
views. Existing light/dark tours do not establish increased-contrast
behavior or a shared visual contract for future components.

Suggested fix: Centralize semantic tints and spacing for touched components.
Support System, Light and Dark only if an in-app preference is useful;
preserve system accent and Increase Contrast. Use restrained warmth in
empty states, not decorative backgrounds behind file tables.

If skipped: Future additions drift in density, color and emphasis.

Acceptance: Screenshot light/dark and increased-contrast states at
minimum widths; status remains understandable without color.

Fusion addendum: per-pair color/tag (Finder-style) in sidebar and
menu bar, a monogram glyph from pair initials, a Reduce-Motion-aware
pulse on the status dot while connecting, `.badgeProminence` on the
numeric conflict badge, and deletion counts in the approval button or
dialog title all fit the same palette work.

Mimo addendum: tint the sync modes themselves (two-way, mirror,
backup) so a screenshot is readable at a glance; adopt the icon's
blue as the default in-app accent (still user-overridable); and keep
one status-symbol vocabulary (spinner, warning, waiting, idle) shared
by sidebar, detail, menu bar and notifications, today each surface
names its own glyphs.

Merged SOL26-20: Current source: `apple/Foldover/Views/FoldMaterials.swift:20`,
PairSidebar and MenuBarView. Preserve the fold palette while checking status
semantics across surfaces. Effort: half a day.

Fifth-pass evidence: status tints are repeated in PairSidebar, MenuBarView,
ArchiveView and other surfaces. `MenuBarArrowAttention.imageset/arrow.svg`
uses `#ff3b30` with original rendering intent, while window attention uses
orange. Consolidate semantic attention/failure/working/connected colors and
verify native light/dark and Increase Contrast rendering before recoloring.

Linux evidence 2027-01-02: GTK status rows use semantic icon classes plus text,
but high-contrast, reduced-motion and accessible-name coverage is absent from
the smoke test. LIN-08-12 keeps the Linux qualification concrete.

### SOL-15: Make the editor's first three decisions obvious

usability — nice-to-have

What this is: The editor exposes folders, mode, schedule, rules,
metadata and advanced options in one form.

Problem: First-time users must scan specialist controls before
saving; its minimum width is 800 points (`PairEditorView.swift:20-33`).

Suggested fix: Keep Name, Folders and Direction visible. Collapse optional
rules and advanced controls while surfacing active nondefaults and
warnings. Preserve the live plan and explain when saving a scheduled pair can start its first run.

If skipped: Pair creation feels more technical than the core task.

Acceptance: A new user creates a safe local pair in under three
minutes; keyboard navigation and edited nondefaults remain discoverable.

Merged SOL26-16: Current source: `apple/Foldover/Views/PairEditorView.swift:33` sets an 800-point floor. Narrow-display and enlarged-text impact requires native verification. Effort: half a day.

Merged MIMO-15: `MainView.swift:22-24` sets an 820-point window minimum;
the sidebar can request 340, detail 320 and inspector 280 points, totalling
940 before dividers. `SettingsView.swift` fixes a 520-point width and the SFTP
picker uses 500 × 520. These source constraints need a current native
wide-sidebar/minimum-window reproduction; clipping was not established here.
Acceptance: extend LayoutStressTests to that case, retain each pane's floor
and verify enlarged text on a 1280 × 800 display. Let the sidebar yield or
adjust min/ideal constraints if the issue reproduces.

Merged MIMO-16, remaining scope: long plan sentences still use a line limit and tooltip; consider an expansion/selection affordance. Large plans should state truncation and may load pages automatically to an explicit cap. The old missing Sync Now action is superseded by the fold workspace. SOL-04 owns complete preview search.

### SOL-16: A trust summary with honest freshness

usability — nice-to-have

What this is: Sidebar status says Ready, In sync or Needs Attention.

Problem: These labels do not distinguish a recent successful check
from one performed yesterday or show when a held pair will run next.

Suggested fix: Show Last checked, Last successful sync and the next scheduled
opportunity, with explicit Waiting for disk/network/review states.
Never call a disconnected folder current.

If skipped: A calm icon can convey more confidence than the evidence.

Acceptance: Frozen-clock tests cover stale, paused, offline and
attention states; relative dates update without frequent global redraws.
A Dock badge can expose pending review while the main window is closed.

Fusion addendum: the menu-bar variant is F-05; a "time travel"
one-liner ("Everything in sync · last checked 10:42 · next ~10:52")
and a sync forecast ("≈ 3.2 GB to copy, about 4 min at recent
speeds", using the rate plumbing shipped in PR 164) are the same data
shown earlier and cheaper.

What this is: The extra shows "In sync" style text but not *when* —
Time Machine's key glanceable. History is already fetched.

Suggested fix: "Synced 12 min ago" under the pair name; complements the
deeper trust summary in SOL-16.

Acceptance: Fixture pairs render relative times; no extra polling
beyond the existing history refresh.

`apple/Foldover/Views/PairSidebar.swift:104-110` and `:134-154`. The sidebar's
three-tier freshness tint, primary within an hour, secondary within a day, soft
orange beyond, is the quietest, most useful trust signal in the app, and it
exists nowhere else. The menu bar's pair rows and the inspector's "Recent Syncs"
both show the same age as flat grey text.

Suggested fix: reuse the same tier function for the menu bar's pair status and
the inspector's history rows, so "how stale is this?" reads the same way in all
three surfaces.

MIMO-25 also proposed an optional "in step for 12 days" history streak. Keep the distinction between last checked and last successful sync; a streak must never hide a failure or disconnected folder.

### SOL-17: A named safety rehearsal for a first pair

novel, delightful, or quirky ideas worth trying — nice-to-have

What this is: The product offers preview, removal protection and optional required approval; automatic runs are permitted by the owner decision in PLAN.md §3.6.

Problem: People still need to understand what archive and Undo
actually recover before trusting them.

Suggested fix: Offer an opt-in rehearsal with disposable sample folders:
create, edit, delete, preview, sync and restore one sample. Label it
clearly and never use a user's selected roots.

If skipped: Recovery remains something first learned under stress.

Acceptance: No real pair configuration is changed; all samples are
removable and the rehearsal can be skipped permanently.

Fusion addendum: a `foldover sim` CLI variant, run a pair in a
scratch dir, is nearly free with `--socket` +
`StateLocation::Directory` (both already work) and demonstrates the
product without touching real data.

MUSE-06: an optional first-sync receipt ("First sync done, N files now protected") can explain the rehearsal outcome without changing a real pair.

### SOL-18: Give versions an expiration receipt

missing features — nice-to-have

What this is: Archives have a fixed 30-day retention policy.

Problem: The browser shows a run's time but not when its recoverable
versions expire.

Suggested fix: Show a compact expiration date and explain that versions live
on that endpoint. Offer a non-destructive Export Copy action before
expiry; do not change retention implicitly.

If skipped: A user can postpone recovery past the pruning date.

Acceptance: Expiry matches the engine's cutoff; exporting preserves
archived originals, metadata and occupied destination files.
Add read-only Quick Look and Reveal for local archive items first, so
users can inspect a version before restoring it.

Fusion addendum: a symlink or `.fileprovider` view of
`.foldover/archive` would give power users Finder-native recovery
without opening Foldover.

`apple/Foldover/Views/ArchiveView.swift:165-170`. The only command is "Put Back".
A user recovering a file cannot preview it, confirm it is the version they want,
or see where it came from. For a local side the archived copy is reachable at
`.foldover/archive/<run>/<path>`, so Quick Look and "Show in Finder" are both
implementable without new agent support.

Suggested fix: offer Quick Look and "Show in Finder" for rows on a local side,
built from the pair's root plus the archive path. For remote archives, provide
an explicit downloaded preview rather than implying local access.

`apple/Foldover/ViewModels/PairSyncViewModel.swift:621-624`. A finished sync
already tells the user the archive folder name. Making that note a link that
opens `.foldover/archive/<run>` in Finder closes the loop between "it archived 48
items" and "here they are" in one click, and needs no new agent support for a
local side.

Verdict for this pass: the blocking and important findings are all in open pull
requests and should be merged after their native checks. What remains here is
polish, and the largest single item is the archive prefix cursor behind the
search in pull request 196, which would let a search find a name without reading
the pages before it.

### SOL-20: Explain a change and let users test exclusions

usability — nice-to-have

What this is: A preview names the operation; skip rules are authored
as gitignore-style text.

Problem: A surprising change does not explain which observation or
rule caused it. Testing a new exclusion currently means another preview.

Suggested fix: Add Why this change? from reconciliation evidence, and a
read-only rule tester with representative matching/nonmatching paths.
Explain deletion versus missing/unreadable paths in plain language.

If skipped: Users troubleshoot by trial and error around potentially
destructive operations.

Acceptance: Explanations come from typed engine facts, not UI
guesses; rule testing uses exactly the engine's matcher and writes nothing.

Merged SOL26-22: Current source: `apple/Foldover/Views/PairEditorView.swift:258` accepts rules without a sample-path result. A Try a Path control should use the engine matcher. Effort: one day.

### F-15: Quiet hours for automatic syncs

novel, delightful, or quirky ideas worth trying — nice-to-have

The second pass proposed a schedule rule such as "never sync between 22:00 and 07:00" for battery use and NAS noise. This remains an optional extension of the existing Schedule/Environment machinery.

Suggested fix: offer explicit quiet hours without changing existing pair schedules.

### F-18: Measure larger content and resume hash buffers

performance problems, stuttering, and jank — nice-to-have

Historical evidence: `crates/foldover-fs/src/root/content.rs` uses a 64 KiB `HASH_BUFFER_BYTES`; Mimo also identified resume-prefix hashing through `io::copy`'s smaller buffer in `root/write/partial.rs:83`. Larger buffers may reduce system calls on huge files; the original review expected this path to remain I/O-bound.

Suggested fix: benchmark 256 KiB to 1 MiB buffers and reuse the content-hash buffer policy for resume prefixes only if measurements justify it.

### MIMO-07d: Sync while approval is pending re-prompts

usability — nice-to-have

Historical evidence: invoking Sync on a needs-approval result can run with zero approvals and return to the confirmation dialog. The exact current flow requires a native reproduction.

Suggested fix: route the command to the existing captured approval request, or disable it while that request is pending. Preserve exact review-token binding.

### MIMO-12b: A wedged IPC handler holds a connection permit

general issues — nice-to-have

`crates/foldover-ipc/src/local.rs:180-235` holds one of 32 connection permits across handler execution; non-permission accept errors end the serve loop. Historical exception-path hardening, not an observed outage.

Suggested fix: bound or cancel handler work appropriately and retry transient accept failures. Acceptance: a stalled handler and transient accept error do not permanently exhaust service.

### MIMO-12d: Long RPC work has no job handle

general issues — nice-to-have

`archive.putBackAll`, endpoint browsing and pairing are single RPCs. PR 166 increased their deadlines, but progress and cancellation still require job handles. Related: SOL26-11 covers whole-run restore specifically.

Suggested fix: use start/poll/cancel jobs when those surfaces next need progress, retaining the current slow-request budgets until then.

### MIMO-13b: Qualify additional local state filesystems

general issues — nice-to-have

Historical evidence: the Linux state allowlist in `crates/foldover-db/src/database.rs` excludes ZFS (0x2fc12fc1), F2FS (0xf2f52010) and bcachefs (0xca451a4e), potentially refusing legitimate local state storage.

Suggested fix: validate locking and durability guarantees on each filesystem before extending the allowlist; retain refusal of remote state locations.

### MIMO-13c: Unsafe crash-record permissions block startup

general issues — nice-to-have

`crates/foldover-db/src/database/starts.rs:73` skips malformed crash-history lines but propagates a failure from `private_file` for wrong ownership or mode.

Suggested fix: decide whether such a crash record can be treated as unreadable without weakening private-state validation. Acceptance: document and test safe startup behavior for malformed content and unsafe permissions.

### MIMO-13d: Keep-copy labels rely on trusted callers

general issues — nice-to-have

Historical evidence: local and SFTP conflict-copy naming interpolate a `from` label into a sibling name; `remote/serve.rs` applies `plain_label`, while current internal callers pass constants.

Suggested fix: validate labels at the common naming boundary if untrusted callers are added. Keep this classified as hardening, not a demonstrated path escape.

### MIMO-14b: Typed numeric limits differ from stepper bounds

usability — nice-to-have

`PairEditorView.swift` gives NumberField a declared range, but typed input bypasses the Stepper. Size and bandwidth setters clamp to safe arithmetic limits rather than the form's smaller upper bounds; the age setter already clamps to its declared maximum.

Suggested fix: apply the displayed size and bandwidth bounds consistently on commit, without changing stored values silently when the control is inactive.

### MIMO-17: The app icon predates the platform's icon style

visual issues and layout problems — nice-to-have

Evidence: `media-sources/icon.png` and `AppIcon.appiconset` ship a
full-bleed dark-navy square with no dark or tinted appearances; at
16 px the folded dart reads as a blob.

Suggested fix: Regenerate in the layered icon template with light, dark and
tinted variants; check legibility at 16 px and on light docks.

Acceptance: Screenshot the Dock in light, dark and tinted modes at
every icon size.

`apple/Foldover/Assets.xcassets/AppIcon.appiconset/Contents.json`, see MIMO-17.
Ten PNGs from 16 px to 1024 px and no `.icon`/Icon Composer asset, so the icon
cannot take the platform's current glass and shadow treatment and scales less
crisply than a vector one. The menu-bar arrows are vector SVG templates, so the
inconsistency is visible in the same asset catalog.

Suggested fix: author the icon as an Icon Composer `.icon` asset, retain asset
license/source provenance and keep the rasters only as a fallback.

### MIMO-18a: Scope Sync All while editing a pair

usability — nice-to-have

`App/Commands.swift` invokes the shared view model for Sync All while selected-pair commands follow the focused main-window value. `MainViewModel.canSyncAll` checks runnable pairs, not whether a pair editor is open.

Suggested fix: decide and test whether global Sync All should remain available during configuration; if it should withdraw, use the existing editor/focused-command policy consistently.

### MIMO-18b: Qualify the Help menu search

usability — nice-to-have

`App/Commands.swift:29` replaces the Help command group. The historical review claimed this removes standard menu-item search, but that native behavior has not been reproduced in this consolidation.

Suggested fix: verify the standard Help search on macOS; append the guide command only if replacement actually removes expected system behavior.

### MIMO-19: Destructive dialogs should name the folder

usability — nice-to-have

The removal dialog does this well ("Remove settings for X?"). "Archive
and Sync", "Put Back All?" and the approval message should name the
pair and its folders, so a reflex tap cannot hit the wrong pair.

Suggested fix: name the pair and actual endpoint folders in approval and whole-run restore dialogs, while preserving captured review context.

Linux evidence 2027-01-02: confirmations name their actions, but preview rows
use A/B without a persistent destination name. LIN-08-05 and LIN-08-11 cover
the direction and accessible-label work. Session 10's open PR 358 (`71c157e`)
implements the folder/item context part with aggregate CI success; the remaining
accessible and long-path acceptance stays in LIN-08-11.

Session 01: open PRs 399 and 402 (`da4fb65d`) continue on Linux. Responses
name the folder they change, the Undo confirmation says which files come back
and that automatic syncs then wait, and removing a pair says its archives
stay in the hidden `.foldover` folder. Checked with a private agent: after a
removal, `pairs`, `history` and `archive` know the pair no more, while
`.foldover/id` and `.foldover/archive/<run>/a.txt` remain in the folders.

### SOL2-34: A remote-folder error can follow selection to another Mac

usability — nice-to-have

`apple/Foldover/Stores/MacToMacStore.swift:223-236` stores the result of
`offered(by:)` in one global error. The remote-folder picker cancels its view
task when the selected Mac changes, but a delayed failure from Mac A can still
publish after a successful request for Mac B. The picker then shows an error
for the wrong device.

Suggested fix: return a request-local folder result or generation-key errors
by device, and discard completion from any request that is no longer the
picker's current Mac. Test a delayed A failure followed by a successful B
selection.

### MIMO-20: A Status intent for Shortcuts

missing features — nice-to-have

`Intents/PairIntents.swift` offers Run, Pause and Preview. An intent
returning the pair's status line ("In sync", "3 conflicts need you")
completes the set and makes automations and Siri genuinely useful.

Suggested fix: add a read-only Status intent using the existing pair-state presentation boundary.

### MIMO-22: Optional notification when a long sync finishes

novel, delightful, or quirky ideas worth trying — nice-to-have

Notifications cover failures and conflicts only, deliberately
(PLAN.md §3.8). An opt-in "tell me when a sync that ran longer than N
minutes finishes" is the one missing alert class in sync tools
(related F-04 and SOL-09 for the notification plumbing).

Suggested fix: offer an opt-in long-run completion alert through the existing notification boundary, without changing silent-success defaults.

### MIMO-23: A run detail sheet

missing features — nice-to-have

The state keeps `run_item` (ADR 0026) and the inspector shows ten
one-line summaries; nothing shows what a past run actually changed.
A read-only change table per run, reusing the preview table's row
model, closes both this and "Older syncs are not listed." (related
SOL-08's run cursor and F-03's export).

Merged SOL26-15: Current source: `apple/Foldover/Views/PairInspector.swift:60-75` shows recent summaries. Searchable run details and local export remain unimplemented. Effort: one to two days.

Retain saved run-item evidence (ADR 0026), searchable outcomes and local export. SOL-08 separately owns complete archive-run paging; a history-detail view alone does not make older retained archive runs reachable.

Suggested fix: expose read-only saved run-item details in a searchable view
with local export over existing history data. Keep archive-run paging in
SOL-08 as a separate acceptance boundary.

### MIMO-24: An opt-in diagnostics bundle

missing features — nice-to-have

PLAN.md §9 promises "an opt-in diagnostics bundle helps support";
nothing implements it. A "Copy Status" gathering the agent version,
pair states, last errors and recent history into the pasteboard is the
small version.

Suggested fix: start with an explicit Copy Status action for versions, pair states, last errors and recent history; let the user inspect diagnostic data before sharing.

### SOL2-27: Define a measurable crash-free release gate

missing features — nice-to-have

`PLAN.md:731,768-770,796-799` requires more than 99.5 percent crash-free
sessions before 1.0, while the no-telemetry design defines neither a session
denominator nor a local crash count. Maintainers therefore cannot establish
that the release gate passed. The opt-in diagnostics bundle above can carry
evidence but does not by itself define or collect the metric.

Suggested fix: adopt a privacy-preserving, opt-in local session and crash
counter that users can inspect through diagnostics, or record an owner decision
that replaces the percentage with a measurable no-telemetry criterion. Define
the observation window and denominator before the beta is used as evidence.

### MUSE-05a: Allow inspector width adjustment

usability — nice-to-have

`MainView.swift` fixes the inspector at 280 points. Long paths and conflict details cannot request more width.

Suggested fix: allow a draggable or ideal width without reintroducing the native .inspector layout-loop crash; retain LayoutStressTests.

### MUSE-05b: Explain the empty detail while loading

usability — nice-to-have

`MainView.emptyDetail` uses Color.clear beside the sidebar spinner, leaving the content pane blank while the catalog loads.

Suggested fix: offer a compact loading explanation or progress view without adding layout feedback loops.

### MUSE-05c: Give the empty inspector an informative symbol

usability — nice-to-have

`PairInspector.swift` uses the sidebar.trailing toggle glyph for its no-selection placeholder.

Suggested fix: consider info.circle or slider.horizontal.3 when touching the placeholder; keep its accessible title.

### MUSE-05e: Qualify the setup badge under Increase Contrast

usability — nice-to-have

`SetupView` uses white text on the accent for its current-step badge. Contrast on user-selected accents has not been measured.

Suggested fix: check Increase Contrast and light/dark screenshots before changing the badge treatment.

### MUSE-05h: Offer focused CLI subcommand help

usability — nice-to-have

`crates/foldover-cli/src/main.rs` keeps one large USAGE string; subcommand --help works but prints unrelated command groups.

Suggested fix: show focused subcommand usage and retain literal help-looking paths or values. Acceptance: relevant flags stay discoverable without changing existing parsing.

### MUSE-05g: Show archive-run counts and bytes

missing features — nice-to-have

`apple/Foldover/ViewModels/ArchiveViewModel.swift:37-41`,
`apple/Foldover/Views/ArchiveView.swift:85-99`. The run list shows only a title.
A pair with thirty runs forces the user to open them one at a time to find the
sync that archived the file they want.

Suggested fix: show item count and total bytes per run. `ArchiveRun`
(`crates/foldover-proto/src/local/archive.rs:24-31`) needs two more fields, which
the agent can sum while it lists the run's folder.

Linux evidence 2027-01-02: archive rows show only a date and keep the run name
in a tooltip. LIN-08-10 adds visible names/counts and keyboard-scannable history.

### MUSE-06b: Offer a compact Undo completion toast

novel, delightful, or quirky ideas worth trying — nice-to-have

The window already registers Edit > Undo for its latest reversible sync; a temporary "Synced · Undo" receipt could teach that command.

Suggested fix: reuse the window model and existing Undo contract; avoid a second success surface when the current completion already offers the action.

### MUSE-06f: Watch a preview from the CLI

novel, delightful, or quirky ideas worth trying — nice-to-have

The fourth pass proposed `foldover watch ID`: periodically re-preview and show one-line diff counts over the existing CLI progress flow.

Suggested fix: make it an explicit read-only watch mode with cancellation and a bounded cadence.

### MUSE-06g: Offer named pair templates

novel, delightful, or quirky ideas worth trying — nice-to-have

Optional editor templates such as "Photos to NAS" could prefill mode, schedule and filters.

Suggested fix: preview the template's complete settings before saving and preserve explicit folder and safety choices.

Linux evidence 2027-01-02: the GTK editor has no templates. Any Linux template
must preserve hidden pair options and require explicit roots and safety choices.

### MUSE-06h: Filter pairs needing attention

novel, delightful, or quirky ideas worth trying — nice-to-have

The fourth pass proposed clicking an attention count to narrow the sidebar to pairs needing review.

Suggested fix: reuse current pair activity state and make clearing the filter obvious.

### MIMO-25b: Show local completion thumbnails

novel, delightful, or quirky ideas worth trying — nice-to-have

Optional thumbnails of a few copied images could add context to the existing completion imprint.

Suggested fix: limit thumbnails to a small local selection and avoid extra remote reads or idle work.

### MIMO-25c: Explain a dropped file with a dry run

novel, delightful, or quirky ideas worth trying — nice-to-have

The third pass proposed dropping one file on the detail to ask what the current pair would do with it.

Suggested fix: reuse engine reconciliation evidence for a read-only explanation; do not create a new pair or write the file.

Linux evidence 2027-01-02: the GTK client has no drop target. A Linux dry run
must use the same read-only reconciliation contract and synthetic fixtures.

### MIMO-25d: Offer a fuzzy pair switcher

novel, delightful, or quirky ideas worth trying — nice-to-have

A keyboard Open Quickly surface could find pairs first and archived runs later.

Suggested fix: reuse the catalog and retain ordinary sidebar navigation.

### MIMO-25e: Offer a pair-status desktop widget

novel, delightful, or quirky ideas worth trying — nice-to-have

A WidgetKit extension could show each pair's one-line status; this is a medium-sized optional platform surface.

Suggested fix: read cached agent status through the existing application boundary and state freshness explicitly.

### MIMO-25i: Show a copy-speed sparkline

novel, delightful, or quirky ideas worth trying — nice-to-have

The existing agent-owned copy-rate samples could drive a small inspector sparkline while a run copies.

Suggested fix: retain honest cumulative-rate semantics and distinguish stalls from missing samples.

### MIMO-25j: Use relative history dates with absolute detail

novel, delightful, or quirky ideas worth trying — nice-to-have

Recent history currently uses absolute dates; "2 min ago" with an absolute tooltip was proposed for quicker reading.

Suggested fix: update relative text at a bounded cadence and preserve exact timestamps for diagnostics.

Linux evidence 2027-01-02: open PR 404 shows Today, Yesterday or the weekday
for the last week, then the date, with the time of day and how long the run
took. It does not refresh on a cadence (a dialog reopened after midnight
shows the new words) and no longer shows exact timestamps: `foldover history
ID` still prints epoch milliseconds. A 12-hour locale is unchecked.

### STEP-completion: Settle the menu-bar icon once on completion

novel, delightful, or quirky ideas worth trying — nice-to-have

`apple/Foldover/ViewModels/MenuBarAnimation.swift:41-64`. The working animation
already cycles four fold-arrow frames at 400 ms and respects Reduce Motion by not
running at all. A single two-frame "settle" when a run finishes would give the
menu bar the same completion beat the main window's completion card has, without
adding a permanent animation. Reuse `MotionStore.preference` so Reduce Motion
users get a static swap.

Suggested fix: reuse MotionStore and the existing frames for one completion transition; Reduce Motion gets a static swap and no idle timer.

Linux evidence 2027-01-02: no equivalent GTK animation exists. Prefer the static
result unless a completion transition has a clear state-communication purpose.

### STEP-timeline: Show an archive-run timeline

novel, delightful, or quirky ideas worth trying — nice-to-have

`apple/Foldover/Views/ArchiveView.swift:85-99`. The run list is a plain list of
titles. Because every run already has a start time and, with the size fields
above, a byte total, a compact horizontal bar per run would turn the archive into
a readable history of how much the pair moved and when, the same story the
inspector's "Recent Syncs" tells in words.

Suggested fix: add a compact timeline only after run counts/bytes exist; retain accessible textual dates and counts.

### STEP-summary: Copy the live pair summary

novel, delightful, or quirky ideas worth trying — nice-to-have

`apple/Foldover/ViewModels/PairEditorViewModel.swift:332-339`,
`apple/Foldover/Views/PairEditorView.swift:363-369`. The editor rewrites
"Changes in either folder go to the other; a file deleted in one folder is
archived in the other. Syncs every 15 minutes." as settings change, which is the
clearest explanation of a sync pair anywhere in the product. Offering "Copy
Summary" on that sentence, and showing the same sentence in the completion
notification, would let a user paste an accurate description into a message to
whoever else uses the folders.

Suggested fix: offer Copy Summary over the existing plan text without changing its safety or schedule meaning.

Linux evidence 2027-01-02: the GTK editor has no live plain-language pair summary
or Copy Summary action. Add one only after direction labels use the same vocabulary.

### MIMO-26a: Cache pair ordering when catalog changes

performance problems, stuttering, and jank — nice-to-have

`MainViewModel.pairs` sorts with localizedStandardCompare on every access, several times per render.

Suggested fix: measure catalog-heavy rendering, then cache the sorted order by catalog revision if material.

### MIMO-26b: Avoid peer-frame front removal and payload copies

performance problems, stuttering, and jank — nice-to-have

`foldover-endpoint/src/link/stream.rs` removes a frame's first byte with remove(0) and copies outbound payloads when prepending a tag.

Suggested fix: measure large-stream allocation/copy cost and use slices or split buffers if the framing driver supports them.

### MIMO-26c: Batch SFTP restore-name availability checks

performance problems, stuttering, and jank — nice-to-have

Historical evidence: SFTP keep/restore sibling selection probes attributes one candidate at a time, up to 100 remote round trips. PR 208 improves observation and archive traversal but does not establish this naming path is batched.

Suggested fix: reuse a parent listing for candidate selection while still rechecking placement atomically or handling collisions.

### MIMO-26d: Avoid catalog-wide status work on icon animation ticks

performance problems, stuttering, and jank — nice-to-have

`apple/Foldover/App/MenuBarScene.swift` reads menuBarStatus while the working icon animates every 400 ms; that status walks the catalog.

Suggested fix: profile large catalogs and cache status only on its observable inputs if the tick work is material.

### MIMO-26e: Avoid duplicate history refreshes

performance problems, stuttering, and jank — nice-to-have

Historical evidence: SyncStore fetches history when a job ends and again when a changed-state check notices the same result.

Suggested fix: coalesce equivalent refreshes without suppressing history from unattended jobs.

### MIMO-26f: Avoid unnecessary equal-state publications

performance problems, stuttering, and jank — nice-to-have

Historical evidence: SyncStore assigns observed states during polling, which may invalidate consumers even when the meaningful state is unchanged.

Suggested fix: measure invalidation before adding equality suppression; preserve progress-counter updates despite WorkProgress's special equality contract.

### MIMO-26g: Keep peer-watch coalescing from occupying a worker

performance problems, stuttering, and jank — nice-to-have

`foldover-endpoint/src/remote/serve.rs` sleeps for CHANGE_QUIET after a watch burst before draining notifications.

Suggested fix: measure worker pressure from many watches and move coalescing to a nonblocking wait only if justified.

### MIMO-26h: Stream SFTP listing work sooner

performance problems, stuttering, and jank — nice-to-have

Historical evidence: SFTP observation buffers a tree listing before processing entries. PR 208 parallelizes content observations; first-result latency and peak listing memory still need measurement.

Suggested fix: profile large server trees and process bounded listing batches if latency or memory remains material.

### `AgentCapability` has three variants but the agent only ever emits `Sync`

general issues — nice-to-have

`crates/foldover-proto/src/local.rs:91-105`,
`crates/foldover-service/src/lib.rs:612-617`, `crates/foldover-ffi/src/lib.rs:116-122`,
`crates/foldover-cli/src/main.rs:377-384`. `health()` hardcodes
`AgentCapability::Sync` on every path, including crash-loop safe mode, where
`safe_mode` carries the real state instead. The FFI and the CLI each carry full
handling for `HealthOnly` and `PairConfiguration`, and the CLI's own test only
exercises `Sync`. A client asking "can this agent sync?" reads a field that
always answers yes, and two branches that look like supported states can never
be reached.

Suggested fix: pick one. Either emit `PairConfiguration`/`HealthOnly` where the
agent genuinely cannot sync and let clients branch on it, or delete the unused
variants and keep `safe_mode` as the single signal.

### `ChangeRowsCache` has no builder tag in its key

general issues — nice-to-have

`apple/Foldover/ViewModels/PairSyncViewModel.swift:104-131`. The cache is keyed
by pair plus `store.rowsRevision`. Its own comment warns that every builder
sharing the cache must be distinguishable by those fields, but nothing enforces
it, and only one builder exists today. A second builder over the same source —
bulk-selection rows, a filtered copy for export, would silently receive the
first builder's rows.

Suggested fix: add a builder identity to `RowsSource` so a collision cannot
compile.

Qualification: only one builder exists today; add identity only when a second builder actually shares the cache.

### `InfoButton`'s popover has no height limit

visual issues and layout problems — nice-to-have

`apple/Foldover/Views/InfoButton.swift:20-36`. The popover is `frame(width: 360)`
with `fixedSize(horizontal: false, vertical: true)`, so its height grows with the
note. The "Skip" and "Folders" notes run past 500 characters; at an accessibility
text size the popover can grow taller than the display and lose its content
off-screen.

Suggested fix: wrap the message in a `ScrollView` with `.frame(maxHeight: 360)`.

### STEP-pair-roots: Warn about identical or nested chosen folders

usability — nice-to-have

`apple/Foldover/ViewModels/PairEditorViewModel.swift:80` and `:130-143`. The
agent rejects identical and nested roots
(`crates/foldover-types/src/pair.rs:98`,
`crates/foldover-engine/src/configuration.rs:641`), but the editor has no local
check, so picking the same folder twice shows no warning and the failure only
appears after clicking Save Pair.

Suggested fix: add a `foldersWarning` that names the problem and include it in
`canSave`, mirroring `dailyWarning`.

### STEP-settings-poll: Qualify polling lifetime in Settings

performance problems, stuttering, and jank — nice-to-have

`apple/Foldover/Views/MacToMacView.swift:102`,
`apple/Foldover/Stores/MacToMacStore.swift:162-189`. `MacToMacView`'s `.task`
starts a 1 Hz loop that issues two IPC round trips per pass. The task belongs to
the Settings window, so the General tab keeps polling Mac-to-Mac state and
shared folders for as long as the window is open, two agent round trips and a
timer wakeup per second on a window that is usually idle.

Suggested fix: monitor only while the Mac-to-Mac tab is selected, and stretch
the interval to 2–3 s; pairing codes are not sub-second events.

Qualification: the task is attached to MacToMacView. Verify SwiftUI tab task lifetime natively before claiming the unselected General tab keeps it alive; the one-second polling cadence itself is source-confirmed.

### STEP-sync-all: Show aggregate progress for Sync All

usability — nice-to-have

`apple/Foldover/ViewModels/MainViewModel.swift`, `apple/Foldover/App/Commands.swift:160-162`,
`apple/Foldover/Views/MenuBarView.swift:34-36`. The command starts runnable pairs concurrently, but offers no aggregate outcome. Nothing says how many pairs
are running, how many are waiting, or when the last one finished, so a user who
clicks Sync All and switches away has no way to tell whether it is still working.

Suggested fix: carry a small aggregate state on `MainViewModel` ("Syncing 2 of
5") and show it beside the menu bar's status line. This falls out of the
concurrency fix in pull request 194.

### SOL26-18: Disclose keyboard steering and Quick Look

usability — nice-to-have

File and line: `apple/Foldover/Views/FoldSheet.swift:174-185,292`

Impact: Arrow/Return steering, Space Quick Look and Delete skipping exist, but the main help emphasizes folding and Command-S. New keyboard users must discover them.

Suggested fix: Add a compact shortcut legend or contextual help.

Effort: two hours

Historical fifth-pass detail: the Pair menu Quick Look command has no explicit Space shortcut. A contextual legend should expose Space without taking ordinary text-entry keys.

### STEP-setup: Make the guide's third step informational or completable

usability — nice-to-have

`apple/Foldover/ViewModels/MainViewModel.swift:667-672` and `:644`. Step 3 is
hardcoded `.upcoming`, and `showsSetup` requires `pairs.isEmpty`, so the guide
disappears the moment a pair exists. The row reads as unfinished work that was
never finished.

Suggested fix: either drop the third step, or mark it informational with no
progress badge.

### STEP-archive-selection: Avoid repeated archive selection lookups

performance problems, stuttering, and jank — nice-to-have

File and line: `apple/Foldover/ViewModels/ArchiveViewModel.swift:139-141`

Impact: Mapping selected rows back to items costs O(selection × loaded items) on the main actor. Affects large recovery selections; no frame-time measurement. Selecting a full 1,000-item page performs about one million path comparisons.

Suggested fix: Build one dictionary or selected-ID set per operation.

Effort: one hour

Fifth-pass evidence: ArchiveViewModel.putBack uses one linear store.items.first lookup per selected row. This is O(selection × loaded items); a native pause has not been measured, so retain it as a profiling/implementation proposal.

### SOL26-10: Held reviews retain two item representations

performance problems, stuttering, and jank — nice-to-have

File and line: `crates/foldover-service/src/sync.rs:89`

Impact: Wire items and a cloned full preview retain duplicate paths/actions for large reviewed plans. Heap impact is not measured.

Suggested fix: Measure retained heap and share one representation if material.

Effort: half a day

### SOL26-11: Whole-run recovery has no progress or cancellation

missing features — nice-to-have

File and line: `crates/foldover-engine/src/archive.rs:141`

Impact: Large restores reserve the pair until all item operations finish, without user-visible counters or cancellation. PR 211 bounds listing memory to 1,000-item pages, but restore remains serial inside one synchronous request and its failure report can still grow without a bound.

Suggested fix: Expose restore-all as a cancellable job with counters and bounded failure detail.

Effort: one day

### SOL26-17: Faint waiting text ignores Increase Contrast

visual issues and layout problems — nice-to-have

File and line: `apple/Foldover/Views/FoldLineView.swift:140,208`

Impact: Waiting names use opacity 0.6 while Increase Contrast handling only adjusts arriving text. Low-vision users receive inconsistent emphasis. Contrast has not been measured.

Suggested fix: Apply the contrast policy to waiting and old-name text; check light/dark screenshots.

Effort: two hours

### SOL2-37: An unavailable fold remains enabled to VoiceOver

usability — nice-to-have

At `apple/Foldover/Views/FoldSheet.swift:821-831`, a fold that cannot run is
only dimmed. VoiceOver still announces an enabled Sync action and can invoke
it, after which the guard silently does nothing. This gives keyboard and
assistive-technology users a different availability contract from the visual
state.

Suggested fix: expose the disabled accessibility state whenever `canFold` is
false and omit the action in that state, while retaining the explanatory hint.
Add an accessibility regression for both available and unavailable folds.

### SOL26-21: Copy a local sync receipt

novel, delightful, or quirky ideas worth trying — nice-to-have

File and line: `apple/Foldover/Views/FoldParts.swift:89`

Impact: The completion imprint already has outcome counts. A plain-text receipt would help users share or retain a troubleshooting record without telemetry.

Suggested fix: Offer Copy Receipt with pair name, counts, duration and failures; omit paths by default.

Linux evidence 2027-01-02: GTK completion shows counts but offers no receipt.
LIN-08-17 keeps the optional affordance subordinate to the existing result.

Effort: half a day

## Linux validation and platform follow-up, 2027-01-02 (r270102-02)

Baseline: `eba03750`. This pass focused on Linux pair creation, editing,
input validation, sharing dialogs and platform-specific wording, while
also reading the rest of `linux/src` and the shared Rust validation and
error paths. Synthetic data only. The macOS review host had no GTK
development files or running container runtime, so all UI evidence is
from source and CI; do not treat unrendered statements as visual proof.

Implemented in open PRs, not merged at consolidation:

- PR 337 (`linux/r270102-02-blocking-warnings`): overlap and unverified
  warnings now block saving with a focused folder error instead of a
  save confirmation that must fail, and the error clears on edit.
- PR 338 (`linux/r270102-02-records-mode`): Backup pairs can keep no
  Foldover records through a dedicated switch, changing a pair away from
  Backup restores records to both sides, and `RecordsUnsupported` blocks
  saving with an actionable focus target.
- PR 339 (`linux/r270102-02-input-validation`): friendly path, name,
  root and filter messages; trimmed fallback for pasted paths that keeps
  picker paths exact; weekday expander opens and focuses; blank filter
  lines are dropped; field focus and error clearing on edit.
- PR 340 (`linux/r270102-02-undo-menu`): recorded pairs keep Undo in the
  pair menu after Preview, restart or Undo, letting the agent report
  when nothing is undoable.
- PR 341 (`linux/r270102-02-device-dialogs`): Stop sharing names the
  device and lost access, pairing codes show in two groups of three,
  the local device ID is selectable, and paired devices share one group.
  The folder picker parent was left unchanged: the adw dialog is an
  in-window sheet and the stacking concern was not reproducible here.
- PR 386 (`linux/r270102-02-linux-access-wording`): permission errors
  keep the Full Disk Access text on macOS and explain folder and user
  permissions on Linux; missing and unreachable roots say Folder A/B;
  paired-device errors say device and the off-state hint points to
  Devices on Linux.

Session 10 alternative: open PR 360, final `88b503b`, independently classifies
Overlap and Unverified as inline blocking errors, preserves all warning text and
focuses the first named folder. Its test-only revision failed both blocking
assertions while the advisory test passed; the final revision passed aggregate
CI and had zero actionable review findings. Reconcile it with PR 337 and with
the error margins/focus work in PRs 369 and 393.

PRs 340 and 341 passed their Linux CI and smoke checks locally on GitHub
at consolidation. PRs 337, 338 and 339 were pushed with compile and
clippy fixes and PR 386 was newly opened; their CI was still pending.
Recheck those PRs before treating them as verified.

The following entries from this pass remain open. Findings that duplicate
LIN-08-02, LIN-08-03, LIN-08-04, LIN-08-06, LIN-08-07, LIN-08-09,
LIN-08-10, LIN-08-12, LIN-08-14 or LIN-08-16 are folded into those
entries instead of repeated here; the remaining entries retain their
own evidence and acceptance.

### LIN-02-01: Linux editor mode hints and role labels are vague

usability and copy — low

Evidence: `linux/src/editor.rs` mode hints say only "Keep extra files in
B" or "Archive extra files in A", and the folder rows stay "Folder A" and
"Folder B" in every mode. The preview detail already derives role labels
in `linux/src/preview.rs`.

Fix: show one explicit line under the mode row: "Copy changes both ways.";
"Copy A to B. Keep extra files in B."; "Copy B to A. Keep extra files in
A."; "Make B identical to A. Extra files go to B's archive."; and its
reverse for Mirror. Optionally title the folder rows "Source"/"Destination"
with their Folder A/B identifier in one-way modes, restoring "Folder A" and
"Folder B" in Two-way sync and keeping validation messages anchored to the
identifier.

Acceptance: every mode explains source, destination and the consequence for
extra files; the selected mode labels still fit at 380px; the fixed-size
dialog does not clip the longer hints; validation still names Folder A/B.

Session 11: open PR 355 shows a full sentence for the selected mode. Source and
Destination titles are still open.

### LIN-02-02: Conflict resolution shows no version details

missing features — low

Evidence: `linux/src/preview.rs` resolve choices are Keep A, Keep B and Keep
both, without sizes, modification times, hashes or a preview of either
version. Users choose between two opaque names.

Fix: add a compare view for a conflict row showing both sides' metadata and,
for small text files, a side-by-side preview, with one action to choose the
winner. Reuse the existing review-token path.

Acceptance: a synthetic conflict exposes both sides' size and time without
leaving the dialog; binary or oversized files remain clearly non-previewable;
resolution still requires an explicit response and preserves the preview.

Session 11: open PR 346 says what each side holds and names choices by effect.
Sizes, times and a comparison are still open; SOL-13 has the design.

### LIN-02-03: Linux editor lacks convenient folder arrangement tools

missing features — low

Evidence: `linux/src/editor.rs` has no swap A/B action, no drag-and-drop for
a folder row, no pair-name suggestion from the first chosen folder and no
templates or home-backup preset. Fields are typed or picked one at a time.

Fix: add Swap folders, accept a dropped folder path on a row, suggest a pair
name from the first folder until the user edits the name, and offer clear
templates such as a Backup from a local folder to a mounted disk.

Acceptance: swapping preserves both exact paths and their options; keyboard
and pointer paths both work; suggestions never overwrite a typed name;
templates fill ordinary editable fields rather than hiding them.

### LIN-02-04: Pairing by address and pairing-window feedback are missing

missing features — low

Evidence: `linux/src/devices.rs` relies on local discovery and points users
to the CLI when discovery is blocked; pending requests show no remaining
pairing time and the code is now grouped by PR 341 but still small.

Fix: add Pair by address using the existing device-ID entry path, show the
pending pairing window and its expiry, and keep the code prominent and
keyboard-copyable. A copy action for the local device ID complements the
selectable ID delivered in PR 341.

Acceptance: pairing succeeds with discovery off when both sides enter the
address and confirm the code; an expired request is distinguishable from a
rejected one; long device names do not hide Pair or Forget.

### LIN-02-05: Background outcomes produce no desktop notification

missing features — nice-to-have

Evidence: Linux has no notification path when an automatic run finishes
with failures, waits for approval or pauses because a folder is unmounted;
the user must open the window and read the detail page.

Fix: notify only for background or unattended outcomes, name the pair and
the required action, and route activation to that pair. Do not notify for
manual runs or duplicate an already visible failure.

Acceptance: a synthetic scheduled failure produces one notification with
actionable text; activating it selects the pair; repeated polling does not
spam; manual runs stay quiet.

Session 11: see SOL-09 for why the agent has to send these.

Session 07: a notification sent by the GTK window would reach a person only
while that window is open, and the window reads the status of the selected
pair only. Session 11's note stands; the agent has to send them.

### LIN-02-06: Sidebar lacks status, search and pair actions

missing features — low

Evidence: `linux/src/main.rs` sidebar rows show mode or a paused state but
not syncing, attention, conflicts or last failure. There is no pair search,
attention filter, context menu or keyboard edit/remove.

Fix: add compact per-pair status indicators, search and an attention filter,
and an accessible context menu for Preview, Edit, Undo and Remove. Keep
destructive actions separated from ordinary ones.

Acceptance: a pair needing attention is identifiable without opening it;
search and filters work by keyboard; edit and remove act on the focused pair
and use the existing confirmations; the rest of the window stays usable.

Session 11: open PR 350 delivers the status of each pair. Search, the attention
filter and the context menu are still open.

### LIN-02-07: Preview actions are limited to the bottom bar

missing features — low

Evidence: `linux/src/preview.rs` offers no export or copy of the change
list, no skip-once for a whole folder, and only the bottom bar exposes Sync
now. Users cannot prepare a troubleshooting list or clear a folder in one
step.

Fix: add a Preview shortcut key, a copy/export action for the visible plan
with paths and intended actions, and a clearly labelled skip-once action for
a folder that still requires the normal review path.

Acceptance: the copied list names changes and directions without implying
unloaded rows are included; shortcuts are discoverable; skip-once never
bypasses required confirmation or token binding.

Session 11: suggested keys are Ctrl+P for Preview and Ctrl+Return for Sync now.
Ctrl+Return must open the same confirmation as the button, both must do nothing
while their button is absent or insensitive, and both belong in PR 387's list.

### LIN-02-08: Archive restore has no selection or whole-run progress

missing features — low

Evidence: `linux/src/history.rs` offers individual Put back only, although
the client and engine expose whole-run restore; large restores would run
without visible counters or cancellation.

Fix: add multi-select and restore-all in the archive dialog, backed by the
existing engine operation or a cancellable job with progress and bounded
failure detail.

Acceptance: restoring a selected subset leaves other items untouched; a
partial failure reports each failed item and keeps the dialog open; progress
and cancel remain keyboard reachable.

Session 01: open PR 343 (`d6f02685`) keeps the archived-files dialog open
after one restore and adds whole-run restore with a confirmation that names
the folder and a result report. It is a second implementation of PR 384's
restore-all. Multi-select, progress and cancellation remain open
(SOL26-11).

### LIN-02-09: Editor lacks inline checks, try-path and SFTP browsing

missing features — low

Evidence: folder existence and readability are checked only on Save;
exclusion rules cannot be tested against a sample path in the editor; SFTP
folders are typed by address only while the Mac offers a server browser.

Fix: validate local folders inline where cheap, add a try-path field showing
which exclusion rule matches, and offer SFTP directory browsing without
removing manual address entry.

Acceptance: inline checks never overwrite typed text or exact picker paths;
a try-path reports the matching rule; browsing cannot escape the server root
or lose a manually typed address.

Session 11: `foldover_client::browse_server` already returns the folders of an
address and its parent. Keep the SFTP trust notice visible, show connecting and
failed states, and explain the next step for an unknown host key and for a
refused login. Closing the browser during a slow connection must leave the form
unchanged.

Session 07: open PR 401 implements the folder browser over
`foldover_client::browse_server`: the trust notice stays visible, connecting
and failed states are shown, and closing during a slow connection leaves the
form unchanged. It shows the agent's reason for an unknown host key or a
refused login without the next step, which stays open here and in LIN-09-05.
The inline folder checks and the try-path control remain open.

### LIN-02-10: Flatpak permits paths the sandbox cannot read

bugs and platform fit — low

Evidence: the Linux editor accepts typed local paths, but inside the Flatpak
sandbox arbitrary paths outside granted locations reach the agent and fail
with permission errors instead of guiding the user.

Fix: distinguish sandboxed builds and either validate against granted
locations or offer a portal-based chooser, with wording that explains how to
grant a folder.

Acceptance: an ungranted path fails before a pair is created and offers the
portal path; a granted folder round-trips unchanged; native package builds
keep unrestricted path entry.

### LIN-02-11: Zero counts and truncated paths weaken result summaries

usability and visual layout — low

Zero counts and the look of failed runs are delivered in open PR 390
(session 09) for the pair page, the undo result and the history. Truncated
change paths stay open.

Evidence: preview completion and history rows print every counter, including
zeros, in one verbose line, and long change paths ellipsize without a
tooltip. A failure or conflict does not stand out from noise.

Fix: build a nonzero outcome summary such as "12 copied · 2 archived · 1
failed", style failures distinctly, keep full counts in history details, and
put the escaped full path in a tooltip or copy action.

Acceptance: a run with only copies omits zeros; failures are visible without
reading every counter; a truncated path is readable or copyable by keyboard.

Session 11: open PR 349 omits zero counts and adds a result row. Tooltips for
truncated paths are still open.

### LIN-02-12: Sidebar attention markers and menu grouping need polish

visual and usability — low

Evidence: sidebar rows have no icons for errors or conflicts, the paused
banner has no Resume action, and the pair menu stacks all buttons flat with
Remove pair directly beside ordinary actions and no menu icons.

Fix: add semantic status icons, a Resume action in the paused banner, and
separators and icons in the pair menu so destructive and navigational
actions are distinct.

Acceptance: status is understandable without color; Resume is reachable
from the banner by keyboard; Remove pair is separated and still confirmed.

Session 11: open PR 350 adds the status icons and open PR 353 makes Remove pair
readable. Resume in the banner and menu separators are still open.

Session 07: open PR 395 turns the sidebar's pause button into a menu of three
lengths, and the banner says when a timed pause ends. Resume in the banner
stays open.

### LIN-02-13: Editor errors and metadata warnings lack assistive context

accessibility and copy — low

Evidence: the bottom problem label has no live announcement or described-by
relation to the fields (focus and clearing are improved by PRs 337 to 339),
and the Metadata expander does not say that changing those options resets
sync history until the confirmation appears.

Fix: give the problem label an accessible relation and polite announcement,
add an icon so errors are not color-only, and explain the reset consequence
in the Metadata section before Save.

Acceptance: a screen reader announces a validation failure when it appears;
the metadata warning is readable before saving; visual and assistive states
agree.

Session 10's PR 360 adds focus and margins but no accessible error relation or
polite live announcement. Those parts, a full UI assertion that blocking saves
issue no create/update RPC, and the metadata reset explanation remain open.

### LIN-02-14: Linux app identity and metainfo need final packaging polish

visual and release readiness — low

Releases and `<provides>` are delivered in open PR 376 (session 09), with
a release hook that adds each version. Hosted screenshots stay open.

Evidence: verify that the icon resolves from the packaged desktop file on
X11 and Wayland, that About uses the application icon id, and that AppStream
metainfo has hosted screenshots for GNOME Software. No packaged desktop was
available here to confirm.

Fix: check the packaged icon and About identity on both display servers and
add hosted screenshot URLs to metainfo when available.

Acceptance: installed packages show the Foldover icon in the dock, switcher
and About; metainfo validates with its screenshots; Flatpak and native
packages agree on identity.

Session 10: open PR 363, final `d09f2e5`, stages the existing 16, 32, 64, 128,
256 and 512 px icons in matching hicolor directories and updates the RPM
manifest. A disposable GNU staging test compared all six files byte-for-byte;
aggregate CI passed and the latest review had zero actionable findings. Small-
size artwork legibility and the rendered dock/switcher/About checks above remain
open; staging more sizes does not prove them.

### LIN-02-15: Remaining Linux interaction and performance work

performance and responsiveness — medium

Evidence: `linux/src/main.rs` polls sync status every 350ms while working and
`linux/src/preview.rs` clears and rebuilds the whole detail page whenever the
status changes, resetting scroll position and focus; `linux/src/main.rs`
reloads the whole catalog on every sidebar selection and flashes a disabled
window. History and archive dialogs build one row per run in a single pass.
LIN-08-14 already covers Devices rebuilds and dropped clicks, LIN-08-02 and
LIN-08-06 cover preview page caching and search, and LIN-08-08 and LIN-08-10
cover archive reachability and history scanning.

Fix: update progress widgets in place and rebuild on job identity or
completion; keep scroll and focus across updates; cache catalog metadata
across navigation or keep content sensitive while loading; page or lazily
append history rows. Measure with the synthetic job proposed in LIN-08-16.

Acceptance: a working sync does not reset scroll or focus every tick;
sidebar navigation does not disable the window; large history dialogs remain
responsive; measurements are recorded rather than inferred.

### LIN-02-16: Additional Linux delight ideas

novel, delightful or quirky ideas — nice-to-have

Evidence: the Linux client already has clear empty states and completion
actions, but few identity or guidance touches. Receipt copy belongs to
SOL26-21 and LIN-08-17, pairing card changes to LIN-02-04, archive restore
to LIN-02-08 and templates to LIN-02-03 rather than new duplicates.

Ideas: visual mode cards with compact direction diagrams for Two-way, Backup
and Mirror; a three-step guided first-pair checklist that ticks Preview and
Sync; a Ctrl+K pair switcher with recent and attention groups; a "Why is
this here?" explainer for a preview row naming the deciding rule; open-folder
and copy-path buttons beside Folder A/B; a next-run line when the agent can
report due times; and a restrained archive timeline with relative dates.

Acceptance: every addition communicates direction, a safe next step or a
real recovery path; reduced motion keeps all content; keyboard completes the
first-pair flow; no decorative telemetry or second success surface competes
with the result.

## Linux pairing and reconnect follow-up, 2027-01-02 (r270102-03)

Baseline: `eba03750`. This pass reviewed Linux device pairing, discovery and
reconnect paths across the GTK app, client, service, endpoint and peer layers.
Synthetic data only. GTK4 4.24.2 and libadwaita 1.10.0 were available through
Homebrew on this macOS host, so `cargo check`, clippy and the GTK feature tests
ran; no Linux display, input method or screen reader was available, so visual
and assistive behavior remains unrendered evidence. Full endpoint library tests
passed (391 passed, 2 ignored); targeted peer and pairing tests also passed.

Implemented in open PRs, not merged at consolidation:

- PR 380 (`linux/r270102-03-pairing-dial`): outbound pairing dials from the
  existing paired listener with a pairing-mode client instead of opening and
  announcing an unrequested pairing window.
- PR 382 (`linux/r270102-03-pending-pairing`): each pairing attempt has a
  token, and an older attempt settling cannot remove a newer request for the
  same device.
- PR 383 (`linux/r270102-03-address-fallback`): reconnect tries every
  advertised address before a remembered address, with a bounded attempt per
  address. It intentionally leaves discovery-based pairing to one address.
- PR 385 (`linux/r270102-03-devices-states`): Devices shows progress while a
  slow action runs and keeps paired devices visible when the local device is
  off. Paired-device grouping also appears in open PR 341; reconcile those
  overlapping layout edits before merging either PR.

All four PRs were still queued in GitHub Actions with no review at
consolidation; recheck them before treating their changes as verified.

The first two findings below deepen LIN-02-04 rather than asking for a second
pairing-by-address UI. LIN-08-14 remains the polling and dropped-action entry;
LIN-02-15 retains GTK rebuild and progress-update work.

### LIN-03-01: Keep an explicitly entered pairing address usable after restart

connectivity and pairing: important

Evidence: the README and limitations guide tell users to pair by address when
multicast is blocked. `foldover peers open` returns the pairing listener's
ephemeral port, `PeerLink::pair` uses the supplied address only for that
pairing dial, and neither side stores or reaches it afterward. The normal peer
listener binds another port, and reconnect uses discovery sightings or a
remembered address, not the address entered for pairing. With discovery
unlisted, the next connection after pairing or restart has no route even
though `linux/peer-smoke.py` proves the identities and shares survive restart.
The smoke script only pairs over loopback and never reconnects or syncs.

Fix: exchange each peer's normal listening endpoint during authenticated
pairing and persist usable candidates on both sides, or provide a supported
stable listener or rendezvous. Do not assume the entered pairing port accepts
normal sync connections. Reuse the bounded candidate attempts delivered in PR
383 and let the device UI replace a stale address.

Acceptance: with mDNS blocked, two agents pair by explicit address, restart,
and complete a real folder sync without discovery; a stale saved address falls
through to another reachable one; a user can replace or remove the saved
address; discovery remains optional throughout.

### LIN-03-02: Try every advertised pairing address

connectivity and pairing: important

Evidence: discovery collects all IPv4 addresses for a device, but
`PeerLink::nearby` retains only `seen.addresses.first()` and
`seen.pairing.first()`, and `PeerLink::pair(device, None)` dials only that one
pairing address. A device with several interfaces can advertise its pairing
window on several addresses while the first is unreachable from the dialer.
PR 383 fixes the same ordering hazard for paired reconnect only.

Fix: carry all pairing addresses through `NearbyMac` or an endpoint helper and
try them with the same bounded sequential policy as PR 383. Keep the
explicit-address path unchanged.

Acceptance: a synthetic sighting with an unreachable first pairing address
and a live second address pairs within the bounded timeout; duplicate
addresses dial once; a device without a pairing window still reports that it
is not open for pairing.

### LIN-03-03: Make peer discovery reversible without stopping the agent

privacy and lifecycle: important

Evidence: `PeerLink::start` chooses `Presence::Unlisted` or `Announced` once,
and `Neighbourhood` has no runtime switch. The Linux Devices action starts
peers and discovery, after which the UI offers only Allow pairing or Close
pairing. Closing the pairing window removes the pairing-port advert but the
agent continues advertising and browsing on the local network. A user who
chose to start discovery cannot stop it without stopping the agent.

Fix: add idempotent start and stop presence operations that withdraw the
mDNS advert, stop browsing and update status. Keep existing paired connections
and configured shares working; make the choice explicit in Devices and
readable through the client API.

Acceptance: after Stop discovery, a second agent no longer sees this device as
nearby and cannot use discovery to pair; already paired connections continue
and a sync still runs; Start discovery announces again; repeated start or stop
is harmless; the control is keyboard reachable.

### LIN-03-04: Report reachable addresses for a wildcard-bound listener

correctness and pairing: important

Evidence: the agent binds `0.0.0.0:0`, but `Node::address` returns
`Endpoint::local_addr`, so `PeerLink::address` and `pairing_address` report
`0.0.0.0:port` in `PeerStatus`. The CLI prints those values and the GUI has no
reachable local address that LIN-02-04 could show. `peer-smoke.py` binds
loopback, so its assertions do not expose the wildcard result on real hosts.

Fix: separate the bind address from advertised or displayed endpoints. Report
usable interface IPv4 addresses and the listening port, or a clearly labelled
primary reachable address, while keeping wildcard binds and loopback tests.
Never present `0.0.0.0` as a connect target.

Acceptance: a default-bound agent on a host with a LAN interface reports at
least one routable IPv4 address in peer status, not `0.0.0.0`; the pairing
window reports a reachable address and port; CLI and GUI present the same
usable endpoint; a loopback-only test still gets `127.0.0.1`.

### LIN-03-05: Keep a pair-code confirmation wait cancellable and time-bound

usability and security communication: nice-to-have

Evidence: after Codes match, `linux/src/devices.rs` replaces the pending
request with only "Waiting for confirmation on the other device…" while the
endpoint waits up to five minutes. No Cancel, expiry time or countdown is
shown. Reopening the Devices dialog restores the code and Cancel because the
pending record still exists, but the waiting user is not told that.

Fix: keep the code and Cancel available during the confirmation wait, expose
the pending expiry or a countdown without needless timer churn, and announce
the waiting and expired states accessibly. Do not let a UI refresh cancel the
agent-side pairing.

Acceptance: a user can confirm and then cancel the waiting state by keyboard;
the other device receives cancellation and the pending request disappears;
the dialog distinguishes expiry from rejection and from the other device
cancelling; reopening the dialog shows the same wait state while it is valid.

### LIN-03-06: Qualify paired reconnect and pairing races in Linux peer smoke

release readiness: important

Evidence: `linux/peer-smoke.py` pairs two local agents by loopback address,
restarts them and checks identities, devices and shares, but does not connect
or sync, does not disable discovery, and covers neither stale addresses nor
overlapping pairing attempts. The GTK `review_and_sync` smoke test is ignored,
and the remaining GTK tests use synthetic agent responses.

Fix: extend the peer smoke setup with deterministic synthetic folders and
failure injection, or add a focused Linux integration test, once the explicit
reconnect path exists. Exercise real agent-to-agent sync rather than a second
unit test of candidate ordering.

Acceptance: Linux CI pairs two isolated agents with discovery unlisted, syncs
a file after restarting both using a saved reachable endpoint, falls back
past a synthetic dead address, and keeps the newest of two overlapping pairing
attempts; all agents and temporary archives are torn down on failure.

---

## Linux keyboard, focus and UX pass, 2027-01-02 (r270102-05)

Baseline: `eba03750`; `origin/main` at consolidation (`af179850`) changed only
ANALYSIS.md after that merge, so the Linux source line numbers below still
match. This pass gave special attention to keyboard navigation, focus and
accessible controls, while reviewing the whole GTK client. Synthetic data and
public source only; no personal files or live sync roots.

Verification note: GTK 4.24.2 and libadwaita 1.10.0 were available through
Homebrew on this macOS host. Every PR below passed
`cargo fmt -p foldover-gtk`,
`cargo clippy --locked -p foldover-gtk --features desktop --all-targets -- -D warnings`
and `cargo test --locked -p foldover-gtk --features desktop` locally (the two
non-ignored unit tests plus new formatter tests where applicable). That is not
a substitute for the Xvfb smoke; the `linux-desktop` GitHub job runs clippy,
unit tests, packaging, `linux/smoke.sh` and `peer-smoke.py`. At consolidation
PRs 354, 359 and 366 had passed the full `linux-desktop` job; 354 also passed
`rust` and `linux-fedora`. GoodPrompt returned zero actionable findings on
354, 359 and 366 (the one blocker it posted on 359 about
`u64::from(bool)`/`is_multiple_of` was a false positive against the pinned
Rust 1.99 toolchain and the green CI, answered on the PR). GoodPrompt timed
out without findings on 369, 372 and 375; the remaining reviews and some
`rust` jobs were still queued behind repo-wide CI congestion. Recheck every
PR's checks and review state before release. All PRs were left open and
unmerged per the session instruction.

### Open PRs from this pass (implementation evidence, not merged)

| PR | Branch | What it changes | Existing entry advanced |
| --- | --- | --- | --- |
| 354 | `linux/r270102-05-sidebar-focus` | Stops sidebar rebuild selection from reloading the pair and stealing focus; same-id reselection is a no-op | LIN-02-15, LIN-08-03 |
| 359 | `linux/r270102-05-live-progress` | Updates the Working view in place (Cancel/heading/bar/label persist), shows agent rate and ETA, adds formatter tests | LIN-08-01 (same ground as open PR 334) |
| 366 | `linux/r270102-05-banner-resume` | Resume button on the paused banner, routed to global or pair resume | LIN-02-12 |
| 369 | `linux/r270102-05-editor-keyboard` | Enter saves the pair dialog; error label gets margins and an ErrorMessage relation to the focused field | LIN-02-13 |
| 372 | `linux/r270102-05-pager-retry` | Pager controls move below the rows; failed pages get a Retry control that stays reachable on page 1 | LIN-08-02/08 follow-up |
| 375 | `linux/r270102-05-close-guard` | Window close dismisses an open AdwDialog first instead of quitting over it | new LIN-05-01 |
| 377 | `linux/r270102-05-a11y-names` | Accessible names for the two icon menu buttons; Ctrl+D registered only outside Flatpak | LIN-08-12 |
| 378 | `linux/r270102-05-empty-sidebar` | Placeholder hint in the empty pair list | new LIN-05-03 |
| 379 | `linux/r270102-05-about-license` | About Legal shows the full Unlicense via `include_str!` | new LIN-05-04 |
| 381 | `linux/r270102-05-selectable-details` | Selectable failure/history subtitles; archive run name shown as subtitle | LIN-08-10, LIN-02-11 |
| 384 | `linux/r270102-05-restore-all` | Restore every file from one archive run through existing `put_back_all` | LIN-02-08 (partial) |
| 387 | `linux/r270102-05-shortcuts-dialog` | F1/menu Keyboard Shortcuts dialog listing real bindings and navigation keys | LIN-08-06, LIN-02-07 |

Overlap warning: PR 359 and open PR 334 both implement LIN-08-01's in-place
progress and rate/ETA; PR 372 and open PR 335 both touch `widgets::pages`
(PR 335 adds response caching; PR 372 moves the nav and adds retry). Reconcile
the overlapping hunks before merging either pair. Do not merge both blindly.

### LIN-05-01: Window close bypasses open in-window dialogs

keyboard safety — important — delivered in open PR 375

Evidence: Ctrl+W and Ctrl+Q are both bound to `window.close`
(`linux/src/main.rs:44`) and there was no `close-request` handler. Editor,
Devices, History, Archive and confirmation surfaces are in-window
`AdwDialog`s, not separate windows, so closing the window while the New/Edit
pair form is open quits the app and discards typed input.

Fix (PR 375): handle `GtkWindow::close-request`; when
`visible_dialog()` is `Some`, call `dialog.close()` (AlertDialog close maps to
its cancel response; a save in flight has `can-close = false` and is left
alone) and return `Propagation::Stop`; otherwise `Proceed`. A manual weak
reference is required because the `glib::clone!` weak-upgrade failure path
emits a bare `return;`, which cannot satisfy a `Propagation` return type.

Acceptance: with the editor open, Ctrl+W closes only the dialog; a second
Ctrl+W closes the window; an unanswered Sync confirmation cancels; the
smoke's final `ui.win.close()` with no dialog still exits. Ctrl+Q currently
shares `window.close`; a dedicated `app.quit` action is a later refinement.
Dirty-form confirmation for the dialog's own Esc/close button remains open
as LIN-05-07.

### LIN-05-02: Icon-only menu buttons lack accessible names; Flatpak Ctrl+D is dead

accessibility — important — delivered in open PR 377

Evidence: the sidebar main `MenuButton` (`linux/src/main.rs:147-154`) and the
pair-options `MenuButton` (`linux/src/preview.rs:334-337`) set only a tooltip,
which GTK exposes as a description rather than a reliable name. Ctrl+D is
registered unconditionally (`main.rs:42`) although the `devices` action and
menu item are omitted in the Flatpak sandbox (`main.rs:142-144,201-203`), so
the accelerator does nothing there.

Fix (PR 377): set an explicit accessible `Label` on both menu buttons matching
their tooltips, and register the Ctrl+D accelerator only when
`!sandboxed()`.

Acceptance: AT announces "Main menu" and "Pair options"; Flatpak has no
Devices accelerator; pointer layout is unchanged.

### LIN-05-03: Empty pair sidebar is a blank panel

visual/onboarding — low — delivered in open PR 378

Alternative in open PR 391 (session 09): with no pair the split view stays
collapsed and the sidebar page is detached, so the start page takes the
whole window and the main menu moves to its header. Take this or PR 378.

Evidence: with no pairs, `show_sidebar` builds an empty `GtkListBox` under
the header (`main.rs:399-487`); only the detail pane has an empty state.
`GtkListBox::set_placeholder` exists in the pinned GTK.

Fix (PR 378): add a centered, wrapping, `dim-label` placeholder
("No pairs yet. Use New pair to compare two folders."). The placeholder is not
a row, so the `ids[row.index()]` mapping is unchanged.

Acceptance: first launch in a wide window no longer shows an empty bordered
list; creating the first pair removes the placeholder; smoke row indexing is
unaffected.

### LIN-05-04: About Legal shows one sentence instead of the Unlicense

polish/licensing — low — delivered in open PR 379

Evidence: the About dialog set `.license("Released into the public domain
under the Unlicense.")` with no `license-type` (`main.rs:204-215`). Setting
`license` flips the type to `CUSTOM`, but the Legal page then contains only
that summary; the full text lives in the repository `LICENSE` and packaged
`copyright`.

Fix (PR 379): `include_str!("../../LICENSE")`,
`license_type(gtk::License::Custom)` and the full text.

Acceptance: About → Legal shows the complete Unlicense; packaged notices are
unchanged; the include path resolves from `linux/src/main.rs`.

### LIN-05-05: Pager controls sit above the rows and a failed first page has no retry

keyboard/UX — medium — delivered in open PR 372

Evidence: `widgets::pages` appends the navigation row before the content
(`widgets.rs:168-178`); a page holds up to `SYNC_ITEM_LIMIT` rows, so after
scrolling to the end the Previous/Next controls are off-screen above. On load
error the content gets a plain label (`widgets.rs:212`) and the nav visibility
expression (`index > 0 || next sensitive || cursors.len() > 1`) hides the nav
for a failed first page, leaving no recovery control.

Fix (PR 372): append content then nav so controls follow the rows; add an
icon-only "Reload this page" button (tooltip + accessible label) that reruns
the current index; keep the nav visible when the last load failed. The Next
handler now clones the shared index cell like the other handlers.

Acceptance: smoke Next/Previous still work by label lookup; a failed page
shows Retry and reissues the same cursor; keyboard focus stays on the pager
controls across pages. A future improvement can show the loaded item range
beside "Page N" (the server does not return a total for filtered pages).

### LIN-05-06: Pair editor cannot be submitted with Enter; error text is unlinked and flush

keyboard/accessibility — medium — delivered in open PR 369

Evidence: the New/Edit `AdwDialog` creates Save but never sets it as the
default widget (`editor.rs:38-107`), so Enter in the name, folder or time
entries does not submit. The bottom error label is added directly to the
`ToolbarView` bottom bar with no margins (`editor.rs:50-53`), and although
validation focuses the offending field (`editor.rs:315,320,339`), the message
has no accessible relation to it.

Fix (PR 369): `dialog.set_default_widget(Some(&save))`; give the error label
18 px side margins; on validation failure attach the label to
`dialog.focus()` via `AccessibleRelation::ErrorMessage`. The multi-line
exclusion `TextView` consumes Enter for newlines.

Acceptance: Enter in a single-line field saves; invalid time keeps the dialog
open with the message and focus; a screen reader can associate the error with
the field. This overlaps LIN-02-13 and the focus/error-clearing work in open
PR 339; reconcile if both merge.

### LIN-05-07: Sidebar restore selection reloads the pair and steals focus

keyboard/perf — important — delivered in open PR 354

Evidence: rebuilding the sidebar calls `list.select_row` for the active pair
(`main.rs:427-429`); the `row_selected` handler unconditionally calls
`row.grab_focus()` and `ui.refresh(Some(id))` (`main.rs:433-438`). On startup
the first poll already loaded the active pair, so the programmatic selection
triggers a second full `load()` and a window-wide sensitivity cycle. A
background poll that rebuilds the sidebar (pair or global-pause change) also
moves focus from the detail to the list.

Fix (PR 354): a `restoring` guard around population/selection makes those
signals restore-only; outside restore the handler focuses and reloads only
when the id differs from `selected`. The narrow `row_activated` path is
unchanged.

Acceptance: startup performs one catalog load for the initial selection;
background sidebar rebuilds do not move focus; the smoke's programmatic
selection of the second pair still focuses its row and updates the title
(`linux/src/tests.rs:187-200`). This is a narrow part of the broader
focus-preservation work in LIN-02-15 and LIN-08-03.

### LIN-05-08: Working view rebuilds several times a second; speed and ETA are hidden

performance/keyboard — important — delivered in open PR 359; same ground as LIN-08-01/PR 334

Same ground in open PR 373 (session 09), which ports the Mac's speed and
time-left formatting as tested pure functions and leaves the rebuild as it
is.

Evidence: while a job runs, the poll loop fetches status about every 350 ms
and calls the full `show_pair` whenever progress changes (`main.rs:262-287`).
`show_pair` clears and rebuilds the action strip and tools
(`preview.rs:46-47,157-167`) and replaces the scrolled content
(`preview.rs:315-319`), so a keyboard user tabbing to Cancel can lose the
focused button within a tick. `SyncProgress.rate` already exists
(`foldover-proto/src/local/sync.rs:292-295`) and the Mac client shows
throughput and ETA, but the GTK status line ignored it.

Fix (PR 359): retain heading/Cancel/bar/detail widgets in a `ProgressView`;
the poll path calls `update_progress` instead of rebuilding, with a
full-rebuild fallback when handles are absent; show decimal throughput and a
ceil-rounded ETA using the Mac client's thresholds, hidden while rate is zero
or the job waits for a peer; add unit tests for units, ETA rounding and
hiding. The full `linux-desktop` job passed on this commit.

Acceptance: focus on Cancel survives progress ticks; Cancel stays one
control; rate/ETA appear only after the agent reports a measured rate and
bytes remain. Use LIN-08-01's broader acceptance (keyboard Cancel across a
tick, one cancellation, accurate outcome) when reconciling with PR 334.

Session 11: open PR 348 covers the same ground as 334 and 359. It also keeps an
open review in place when other pairs change.

Session 10: open PR 361 (`02f47a4`) is a smaller rate/ETA-only alternative with
aggregate CI success. It does not retain the Working widgets or solve focus and
scroll stability; those acceptance items remain here and in LIN-08-01/LIN-02-15.

### LIN-05-09: Paused banner offers no Resume, especially in narrow windows

keyboard/UX — medium — delivered in open PR 366; implements LIN-02-12 banner acceptance

Evidence: the pause banner is text-only (`preview.rs:113-120`). The global
Resume control is the button at the bottom of the sidebar
(`main.rs:453-485`); in collapsed navigation the sidebar is hidden while a
pair is open, so a narrow-window user reading "Automatic syncs paused for all
pairs" must navigate back to find Resume. Pair-level pause otherwise needs
the pair menu's "Resume schedule".

Fix (PR 366): give the banner a Resume button; the handler chooses
`resume_automation` for global pause or `resume_pair(active)` for a
pair-only pause, through the existing `perform` guard.

Acceptance: banner Resume is keyboard reachable in both widths; the correct
RPC fires for global vs pair pause; the banner clears after reload.

### LIN-05-10: Failure, history and archive text cannot be copied; run name is tooltip-only

accessibility/copy — low — delivered in open PR 381; advances LIN-08-10 and LIN-02-11

Evidence: failure rows (`preview.rs:650-658`) and history rows
(`history.rs:53-69`) use non-selectable subtitles even though root path rows
already set `subtitle_selectable`. Archive run rows show the localized date
as title and the UTC run folder only in a tooltip (`history.rs:129-131`),
which keyboard and touch users cannot reach.

Fix (PR 381): selectable subtitles for failures and history; archive run name
moves into a selectable subtitle (tooltip removed as redundant).

Acceptance: long messages and run ids are selectable/copyable; rows still
wrap with the default unlimited subtitle lines.

### LIN-05-11: Restore an entire archive run is missing from the GTK UI

missing feature — medium — delivered in open PR 384; partial LIN-02-08

Evidence: the archive items dialog only restores one file
(`history.rs:141-237`), while the client already exposes `put_back_all`
(`foldover-client/src/lib.rs:337-357`) and the service implements
`ARCHIVE_PUT_BACK_ALL`.

Fix (PR 384): a footer "Restore all" action in the Archived files dialog with
a scope/policy confirmation, the bulk RPC, and a
"restored · placed beside newer files · failed" summary alert, followed by a
window refresh.

Acceptance for the delivered slice: cancel does nothing; success closes the
items dialog and reports counts; errors use the existing dialog path.
Remaining LIN-02-08 scope: multi-select subset restore, progress and
cancellation for very large runs, and an inline list of partial failures
(the bulk result carries `failures` but the alert shows only the count).

Session 11: the bulk confirmation should name the folder and the number of items,
and each failed item should be listed with its reason.

Session 01: open PR 343 is that second implementation. The confirmation
names the folder and says nothing is replaced, and the report lists the
first failures with their reasons.

### LIN-05-12: No in-app keyboard shortcuts overview

keyboard discoverability — medium — delivered in open PR 387; advances LIN-08-06 and LIN-02-07

Evidence: bindings exist only in code and the README (`main.rs:41-44`); the
main menu lists commands but not their accelerators in a dedicated overview.

Fix (PR 387): `linux/src/shortcuts.rs` builds an AdwDialog with the real
bindings (Ctrl+N/D/R/F5/F1/Ctrl+W/Ctrl+Q; Ctrl+D row omitted in Flatpak) and
the GTK navigation model (Tab, arrows, Enter/Space, Esc), opened from the
main menu and F1. Key labels use static Pango `<tt>` markup.

Acceptance: every listed shortcut is actually bound; the dialog scrolls at
520 px height and closes with Esc; no invented Ctrl+P/Ctrl+K bindings.
Path search itself remains SOL-04/LIN-08-06 and is not solved by this dialog.

### LIN-05-13: Pair-options popover lacks menu keyboard semantics

keyboard/accessibility — medium — open

Open PR 388 (session 09) makes the **Remove pair** entry visible in the
light style (it was the popover's own color and still took clicks) and gives
the entries the normal weight. The keyboard semantics stay open.

Evidence: the pair menu is a plain `GtkPopover` containing a vertical `Box` of
flat `Button`s (`preview.rs:334-430`). Tab reaches every button, but GTK does
not provide arrow-key menu navigation inside a generic box, and AT sees a
generic group rather than a menu. The main window menu already uses
`gio::Menu` + `MenuButton`.

Fix: model pair actions as window actions scoped to the displayed pair (or
replace the box with a `GtkListBox` that implements roving focus and set the
popover/container accessible role to menu). Keep the existing confirmations
and review-token flows; do not move destructive Remove beside ordinary
actions without a separator (LIN-02-12).

Acceptance: Up/Down move between items, Enter activates, Esc closes and
returns focus to the Pair options button; a screen reader announces a menu
and item position; pointer layout stays compact.

### LIN-05-14: Window geometry and last selected pair are not remembered

missing feature/polish — low — open

Evidence: the window always opens at 1000x700 with a 380x380 request
(`main.rs:122-130`), and `selected` starts as `None`, so launch always
selects the first sorted pair (`main.rs:85-87,110`).

Fix: persist width/height/maximized and the selected `PairId` in a small
XDG state file under `XDG_STATE_HOME/foldover/` (or GSettings if the project
adopts a schema), written on close and selection change; restore only when
the id still exists.

Acceptance: resize, select a non-first pair, close and reopen; geometry and
selection return; a removed saved id falls back to the first pair without an
error.

### LIN-05-15: The offline "Start agent" action assumes systemd

general issue — medium — open

Partly delivered by open PR 370 (session 09): without a user manager,
without systemd installed and with the unit missing, the message says which
and what to do instead of raw systemctl output. The button is still offered
on every non-Flatpak build.

Evidence: `foldover_os::start_user_agent` runs
`/usr/bin/systemctl --user --no-ask-password start foldoverd.service` and
returns its stderr on failure (`crates/foldover-os/src/lib.rs:54-67`). The
GTK offline view shows Start agent for every non-Flatpak build
(`main.rs:370-388`), including source builds and non-systemd Linux, where the
click yields a raw "Could not start foldoverd.service" error. The README
already tells source users to run `dist/foldoverd` themselves.

Fix: detect a usable user systemd (for example the user runtime unit path or
`systemctl --user is-system-running`); when absent, replace or augment Start
agent with guidance and a copyable `foldoverd` command (and a link to the
README service section). Keep the 30x100 ms socket wait after a successful
start.

Acceptance: with `systemctl` absent from PATH the offline screen offers the
manual command instead of a dead-end error; on a systemd host the existing
start-and-wait flow is unchanged.

### LIN-05-16: Waiting-for-remount state offers no Cancel

correctness/UX — low — open, needs an engine test first

Evidence: `SyncStatus::Waiting` renders only "Reconnect folder X to
continue." (`preview.rs:296-299`), while `Interrupted` renders a Cancel
button (`preview.rs:300-313`). `wait_for` inserts a Job carrying a cancel
flag (`crates/foldover-service/src/sync.rs:676-712`), and `cancel()` calls
`jobs.cancel(id)` for a non-interrupted job
(`crates/foldover-service/src/lib.rs:354-370`), but it is unverified whether
the watcher that resumes an unattended run when the folder returns honors
that flag and leaves the Waiting state.

Fix: add a service/engine test that puts a pair into Waiting, cancels it,
restores the root and asserts the run does not resume and status leaves
Waiting; then expose Cancel in the Waiting branch using the existing
`cancel_sync` path. If cancellation cannot stop the remount watcher, add
that guard first.

Acceptance: cancel a waiting pair; remount the folder; no sync starts and the
UI no longer shows Waiting; the cancel is audited like other cancellations.

### LIN-05-17: The pair editor can be closed with Esc/X without a dirty check

data-entry safety — medium — open

Evidence: PR 375 guards closing the whole window while a dialog is open, but
the editor `AdwDialog`'s own close button and Esc call `dialog.close()`
directly; `can_close` is only set false while Save is in flight
(`editor.rs:81-82,90`). A half-filled New Pair form is discarded immediately.

Fix: track whether any field differs from `original` (name, roots, mode,
schedule, options, exclusions); on the dialog's close attempt show
Save / Discard / Cancel, reusing the existing validation and save path; keep
`can_close = false` during the save RPC. An untouched form closes without a
prompt.

Acceptance: Esc on an untouched form closes; a dirty form asks; Cancel
returns focus to the form with input intact; a save in flight cannot be
interrupted by Esc.

### LIN-05-18: Extend the GTK smoke for focus retention and close behavior

test gap — medium — open; feeds LIN-08-16

Evidence: the ignored `review_and_sync` smoke asserts one row-focus case
(`linux/src/tests.rs:187-200`) but not focus survival across progress ticks,
Tab order, the Ctrl+W dialog-first behavior from PR 375, banner Resume (PR
366) or Enter-to-save (PR 369). The smoke already runs under Xvfb in
`linux-desktop`.

Fix: add assertions to the existing fixture rather than a second agent:
focused Cancel/action survives a synthetic progress update; Ctrl+W closes
the open confirmation/editor but not the window; Enter in the name field
submits; the paused banner action calls the resume RPC (or assert the button
is present and sensitive with a paused fixture).

Acceptance: CI fails if a progress rebuild removes the focused action or if
Ctrl+W closes the window over a dialog; keep the test deterministic with
`GTK_A11Y=none`, `GSK_RENDERER=cairo` and animations disabled as in
`linux/smoke.sh`.

## Linux mounts, agent connection and rendered-window pass, 2027-01-02 (r270102-09)

Baseline: `eba03750`, reviewed against a moving `origin/main`. This pass read
all of `linux/src`, Linux packaging and CI, the client, IPC, host, OS,
watcher, endpoint (watch, share, pair, identity), scheduler, poll, readiness
and SFTP transport code, and checked `notify` 8.2.2 and libadwaita 1.5.0
sources where a finding depended on them. Unlike the earlier Linux passes it
also ran the real agent and GTK window: a private Linux container with GTK
4.14.5 and libadwaita 1.5.0, Xvfb, Openbox and xcompmgr, on synthetic
folders. Twenty-one screenshots of `origin/main` at `bee4a7fe` and more of
each change were inspected. They confirm LIN-08-03, LIN-08-10, LIN-08-13,
LIN-02-11, LIN-05-03 and LIN-05-06 as stated. The container lacked Adwaita
Sans (DejaVu Sans was used), so typography and text metrics are not
qualified. The dark style was only seen through a forced `GTK_THEME`, which
is GTK's theme and not libadwaita's own dark rendering. One suspected bug
was refuted against upstream source: `AdwAlertDialog` does not parse Pango
markup (`heading-use-markup` and `body-use-markup` default to false in
1.5.0), so file names in its dialogs are safe.

### Open PRs from this pass (implementation evidence, not merged)

Each was checked in the Linux container before pushing (clippy with
`-D warnings`, unit tests, and `linux/smoke.sh`'s flow with debug binaries
for every PR that touches `linux/src`), and its change was rendered and
inspected. CI and review states were read from the PRs when this section was
written; read them again before relying on them.

| PR | Branch | What it changes | Existing entry advanced |
| --- | --- | --- | --- |
| 365 | `linux/r270102-09-share-detection` | Linux `Root::network_source()` reads the mount's type and source from `/proc/self/fdinfo` and `/proc/self/mountinfo`, so mounted shares are polled for other computers' changes every five minutes and copy in parallel; GVFS places are read from their mount spec | new ground; see the note under this table |
| 370 | `linux/r270102-09-agent-connection` | The last answer stays on screen under a banner while the agent is busy or away; a page replaces the window only when nothing is shown and is rebuilt only when its content changes; an agent of another version gets a page with **Restart agent** (`systemctl --user try-restart`), the two versions named; systemctl's complaints worded for the person and asked in English; a spinner until the first answer | LIN-08-09, LIN-08-13, LIN-05-15 |
| 371 | `linux/r270102-09-folder-access-guidance` | An unreadable folder no longer sends Linux users to Full Disk Access; `foldover_os::folder_access_guidance()` answers per platform, with the macOS message unchanged byte for byte | new ground |
| 373 | `linux/r270102-09-transfer-rate` | Speed and time left on the progress line, ported from the Mac with tested rounding | LIN-05-08 (same ground as PR 359) |
| 374 | `linux/r270102-09-linux-docs` | `linux/` and its commands in AGENTS.md; two stale PLAN.md statements corrected | none (documentation) |
| 376 | `linux/r270102-09-appstream-releases` | `scripts/release-metainfo.py` lists each release for Linux software centers from the post-bump hook and refuses a hand-bumped tag that forgot it; `<provides>` and `<supports>` in the metainfo; a regression test in CI | LIN-02-14 (releases and identity; screenshots stay open) |
| 388 | `linux/r270102-09-remove-pair-visible` | **Remove pair** can be seen in the light style (it was the color of the popover, still clickable); menu entries take the normal weight; the smoke test refuses the class combination | LIN-05-13 (visibility only) |
| 389 | `linux/r270102-09-sftp-error-once` | A failed SFTP connection quotes ssh's line once, not twice | new ground |
| 390 | `linux/r270102-09-result-counts` | Only counts that are not zero, in the pair page, the undo result and the history; a run with failures reads "Finished with errors" in the error color, one waiting for approval takes the warning color | LIN-02-11 (zero counts and emphasis) |
| 391 | `linux/r270102-09-first-launch` | With no pair to list, the split view stays collapsed and the sidebar page is detached: the start page takes the whole window and the menu moves to its header; the first pair attaches the sidebar again | LIN-05-03 (alternative to PR 378) |
| 392 | `linux/r270102-09-schedule-line` | One sentence under the pair title says when it syncs on its own | none (new; the last-sync time is still open) |
| 393 | `linux/r270102-09-editor-feedback` | While saving waits on the agent (up to a minute for an SFTP server that does not answer) the form and Save are disabled, a spinner turns beside Save and the line under the form says "Checking the folders…"; that line keeps the form's margins | LIN-08-03 (the editor only), LIN-05-06 (margins) |

Why PR 365 matters and what it did not change: before it,
`Root::network_source()` returned `None` on every non-macOS target, so
`ChangePoll::check` (`crates/foldover-engine/src/poll.rs:73`) skipped every
mounted share as "a local disk is watched". inotify reports nothing on CIFS
and FUSE for changes made by other computers, so a **When files change** pair
with a mounted share noticed such edits only through the hourly
verification, although the guide promises a check every few minutes. GVFS
and sshfs mounts also fell through `medium()` as unknown, which copies one
file at a time. The procfs lookup reads no mounted filesystem, so a share
whose server is gone cannot stall it. It was not exercised on a real SMB,
NFS or GVFS mount: the fixtures follow procfs(5) and the gvfs 1.56.1 sources.
Acceptance on a desktop with a GVFS SMB mount: the pair reports a network
source and is polled every five minutes.

Overlap warning: PR 391 and open PR 378 both address LIN-05-03, one by
removing the empty sidebar, the other by giving it a placeholder; take one.
PR 373 and open PR 359 both add speed and time left (PR 359 also keeps the
Working view in place). PR 393 and open PR 369 both touch the editor's
bottom line. PR 390 and open PR 381 both touch the history and failure rows.
PR 370 and open PR 368 both change how the window shows an unavailable agent
(PR 368 replaces the detail only; PR 370 keeps the detail under a banner).
PR 370 and PR 391 both extract `Window::open`'s menu into `main_menu()` with
the same text. Reconcile each pair before merging both.

Session 10: open PR 364, final `e3b681a`, is another documentation alternative.
It updates AGENTS.md, PLAN.md, README.md and ADR 0004, and its review caught and
fixed an unqualified Flatpak background-sync claim. Doc checks and aggregate CI
passed; the latest review had zero actionable findings. Reconcile its hunks with
PR 374 rather than merging both documents independently.

### LIN-09-01: Linux change watches die at unmount and are never re-armed

correctness — important — needs Linux reproduction

Evidence: the kernel removes inotify watches at unmount and sends
`IN_UNMOUNT` and `IN_IGNORED`. `notify` 8.2.2 translates neither into an
event (`inotify.rs:196-400`), so its path map goes stale without telling
anyone. `RootWatcher::set_roots` keeps any path already in its map and never
calls `watch()` on it again (`crates/foldover-endpoint/src/watch.rs:115`),
and `Scheduler::watch` returns early while the folder list and the
unwatchable set are unchanged
(`crates/foldover-service/src/schedule.rs:537-574`). A root that goes away
and comes back at the same mount point (external disks, fstab and systemd
mount units, autofs) is therefore watched no longer, and the pair keeps
working through the hourly verification only. macOS is covered by FSEvents
and the volume cursor replay.

Fix: record the identity of what a watch was armed on and re-arm when it
changes, marking the pair changed because it may have changed while away.
On Linux the mount ID from `/proc/self/mountinfo` for the containing mount
answers without touching the mounted filesystem; PR 365's lookup in
`foldover-fs` reads it. Roots that stay unwatched must be probed on each
tick, not only when the pair list changes.

Acceptance (Linux, root): bind-mount a tmpfs over a watched root, write a
file and see the pair run within `QUIET`; unmount, mount again, write and
see it run again. Without the fix the second run waits for the hourly
verification.

### LIN-09-02: An unwatchable Linux folder is re-walked every tick and the cause is dropped

performance and diagnosability — important — needs Linux reproduction

Evidence: a root whose `watch()` fails is retried on every scheduler tick
(5 s) for as long as it is in `unwatchable` (`schedule.rs:537-574`). On
Linux `watch()` walks the whole tree and adds one inotify watch per
directory (`notify-8.2.2/src/inotify.rs:385-416`), so a tree beyond the
per-user watch limit (`fs.inotify.max_user_watches`, shared with every other
program that watches files) or on a filesystem that refuses inotify is
re-walked every tick, for as long as the agent runs. `notify` maps `ENOSPC`
to `ErrorKind::MaxFilesWatch`, which `set_roots` replaces with "Cannot watch
this folder" (`watch.rs:115-118`), and `Scheduler::watch` drops even that
(`schedule.rs:558-561`). The person is never told that **When files change**
became hourly. The tick loop awaits each `run_due` before the next tick
(`schedule.rs:676-690`), so a walk longer than 5 s runs back to back.

Fix: keep the error kind. Distinguish a missing folder (a cheap `stat`,
retried each tick, as now) from one that cannot be watched (retried at most
once a minute). Surface the cause on the pair through a `#[serde(default)]`
field so older agents still answer older clients, with the
`fs.inotify.max_user_watches` guidance when the limit is the cause.

Acceptance: with a folder beyond a lowered `max_user_watches`, the agent
adds watches at most once a minute, the pair says it syncs hourly because
of the watch limit, and other pairs keep their cadence.

### LIN-09-03: A hung mount can stall the scheduler tick

robustness — important — needs Linux reproduction

Evidence: `run_due` calls `Scheduler::watch` inline (`schedule.rs:795`),
and `set_roots` calls `canonicalize()` on every root whenever `watch()` is
not short-circuited (`watch.rs:83`), which is so whenever any pair is
unwatchable (LIN-09-02) or the folder list changes. On a hard NFS mount
whose server is gone, that `stat` sleeps in the kernel until the server
returns. The tick loop awaits `run_due` before the next tick, so every later
tick waits behind it and no pair, local ones included, gets a scheduled run.
Probes, replays and polls already run on the blocking pool; only the watcher
path does not.

Fix: move watcher reconfiguration off the tick (one reconfiguration at a
time, with a bounded wait), or pre-check roots with
`statx(AT_STATX_DONT_SYNC)` and skip those that would block.

Acceptance: a hard NFS mount to an unreachable address with one pair on it;
every other pair keeps its schedule for an hour, and the agent's blocking
pool does not grow.

### LIN-09-04: An SFTP pair cannot be saved while its server is unreachable

usability — medium

Evidence: on a real Linux agent,
`foldover pairs add "Media server" C sftp://alice@127.0.0.1:9/srv/media sync`
exits 1 with "The Right folder's server is unreachable: ...".
`Engine::check_pair` yields no warning for a root that will not open
("saving reports that itself", `crates/foldover-engine/src/readiness.rs`),
and saving refuses. A person setting up a pair for a NAS that is switched
off must switch it on first; the editor waits up to 150 s to say so.

Fix: let a pair with an unreachable remote root be saved with a warning
that names the folder, and show it in the waiting state
(`SyncStatus::Waiting`), or offer "Save and check later". The first sync
still verifies the folder.

Acceptance: a pair with an unreachable SFTP root can be saved, reads
"Reconnect folder B to continue", and syncs once the server answers; a wrong
path on a reachable server is still refused.

### LIN-09-05: SSH host-key failures give no guidance

usability — medium

Evidence: the agent runs `ssh` with `BatchMode=yes`
(`crates/foldover-net/src/sftp.rs:175-196`), so an unknown or changed host
key fails instead of prompting, and the editor shows ssh's "Host key
verification failed." under the form. The editor's SFTP notice warns about
trust but does not say that Foldover connects only to servers whose key is
already in `~/.ssh/known_hosts`.

Fix: when the failure is a host-key refusal, say how to proceed: connect
once with `ssh user@host` in a terminal, check the fingerprint, then try
again. Classify it in the transport rather than by matching text in the
editor.

Acceptance: an unknown host and a changed key both show the guidance in the
editor and the CLI; a changed key also leads the person to ssh's own warning
in the terminal.

### LIN-09-06: The SFTP notice shifts the form mid-typing and speaks of resource forks

visual and copy — low — verified by rendering

Evidence: typing `sftp://` into a folder field inserts a three-line label
between the folder rows and the settings (`linux/src/editor.rs:133-148`),
pushing Mode, Schedule and everything below down by about 64 px on the sixth
keystroke. The text ends "Files with resource forks cannot be copied", a
macOS concept, in every Linux build.

Fix: place the notice where nothing moves (the group's description, a row
subtitle, or a notice shown after the field loses focus), and drop the
resource-fork sentence on Linux.

Acceptance: typing an SFTP address moves no row; a screenshot of the editor
at 520 px shows the notice.

### LIN-09-07: Messages name folders Left and Right, say "this Mac", and repeat themselves

usability and copy — medium

Evidence, from a real Linux agent: `PairRootError` says "The Right folder is
missing; connect its disk or share" and "The Right folder's server is
unreachable" (`crates/foldover-endpoint/src/pair.rs:13-16`) while both
desktop apps say Folder A and Folder B. The CLI prints "Agent error -32005: "
before the message. Peer, lease and engine messages say "this Mac" and "the
other Mac" (`foldover-endpoint/src/lease.rs:28,82`,
`remote/serve.rs:1056`, `foldover-service/src/peer.rs:177-180`,
`foldover-engine/src/target_catalog.rs:156-163`). A write failure reads
`Write failed at "another.txt": Write failed: Permission denied (os error
13)`. `foldoverd` logs "Mac-to-Mac is unavailable" on Linux
(`crates/foldoverd/src/main.rs:80`). Tests assert on several of these
strings (`foldover-service/src/lib.rs:2628`, `history.rs:234`), so they
change together.

Fix: one vocabulary for messages people read ("Folder A" and "Folder B",
"this computer" and "the other computer"); the CLI hides the JSON-RPC code
unless asked for it; a failure is wrapped once.

Acceptance: no string shown on Linux says Left, Right or Mac for a folder or
a computer; `foldover pairs add` prints the message without a code.

### LIN-09-08: Start the agent at login from the app; a Preferences window

missing features — important

Evidence: the user service ships disabled ("Choose **Start agent** to run it
for this login", `linux/README.md`), so after a reboot nothing syncs until
Foldover is opened and the button pressed; automatic startup needs
`systemctl --user enable --now foldoverd.service` in a terminal. The GTK app
has no settings at all: no place for the automatic effort, although
`foldover_client::set_automatic_effort` exists, and no Ctrl+,.

Fix: a small `AdwPreferencesWindow` with "Keep the background agent running
from login" (`systemctl --user is-enabled` to read it, `enable --now` and
`disable --now` to set it, through `foldover-host` as PR 370 does for start
and restart), hidden where no user manager runs and in the Flatpak, and
"Run automatic syncs at full speed". Enabling stays an explicit choice
(LIN-08-13, PLAN.md §3.6).

Acceptance: with the switch on, a scheduled pair runs after a reboot without
the window being opened; the switch reads correctly after enabling from a
terminal; the Flatpak shows no switch.

### LIN-09-09: Gentle automatic syncs do not lower I/O priority on Linux

performance — medium — needs an owner decision

Evidence: automatic syncs default to gentle (ADR 0054: one at a time, at low
priority). On Linux `ThreadEffort::enter` does nothing
(`crates/foldover-os/src/lib.rs`), and rustix 1.1.6 has no `ioprio_set`. The
scheduler still runs one automatic sync at a time, but at the person's own
I/O and CPU priority, so a large automatic copy competes with foreground
work.

Fix: lower the I/O priority (`ioprio_set`, idle class) and the niceness of a
gentle run's threads on Linux. Both need `unsafe` or a crate that wraps
them, which the workspace forbids outside audited driver modules; record the
decision in `foldover-os`.

Acceptance: during a gentle automatic sync `ionice -p <pid>` reports idle
and a foreground copy keeps its speed; a manual sync is unchanged.

### LIN-09-10: Qualify the agent's environment under the user service

risks — medium — not reproduced

- `SSH_AUTH_SOCK`: the agent runs `ssh` with the user manager's environment.
  If the session's agent socket is not imported there, a key with a
  passphrase in the keyring's agent fails with "Permission denied
  (publickey)"; unencrypted keys work either way. Check under GNOME on
  Wayland with the agent started by systemd.
- The Secret Service store makes blocking D-Bus calls
  (`crates/foldover-os/src/peer_identity/secret_service.rs:31-45`), and
  `foldoverd` awaits `start_peers()` before it serves the socket
  (`crates/foldoverd/src/main.rs:78-81`). Without a provider, or with a hung
  one, the socket appears late and the window reports the agent as
  unavailable meanwhile. Load the identity off the startup path or give it
  a deadline.

Acceptance: a scheduled SFTP pair with a passphrase-protected key syncs
when the agent was started by systemd; on a system without a Secret Service
provider the socket answers within a second of startup.

### LIN-09-11: Linux never reports what a filesystem can keep

general issue — low — extends F-07

Evidence: `FilesystemFeatures::from_reports` exists only for macOS
(`crates/foldover-fs/src/features.rs`), so every feature is `NotReported` on
Linux and `keeps_extended_attributes` warns for nobody. An exFAT or FAT
target, or CIFS without xattrs, learns that it cannot store extended
attributes from failures during the first sync. `statfs`'s `f_type` gives the
filesystem type, and PR 365's mount lookup gives the source.

Acceptance: a pair with an exFAT target and extended attributes switched on
is warned before saving, as an SFTP target is.

### LIN-09-12: Debian package removal leaves the agent running

packaging — medium — extends F-06 and LIN-08-13

Evidence: the RPM stops the agent on removal (`%systemd_user_preun`,
`linux/package-rpm.sh:55-56`). The Debian package has no maintainer scripts
(`linux/package.sh`), so removing it deletes the unit file while the process
keeps the socket until logout. Neither package restarts a running agent
after an update, by design; PR 370 moves that step into the app.

Fix: a `prerm` that stops `foldoverd.service` for logged-in users (through
`systemctl --user -M user@.host`), tested on Debian. Keep the choice not to
restart on update.

Acceptance: after `apt remove foldover`, `foldover status` fails and no
`foldoverd` process remains.

### LIN-09-13: The Flatpak cannot reach SFTP servers or pair devices

owner decision — medium

Evidence: `flatpak build-finish` grants no network
(`linux/package-flatpak.sh:44-46`), so the edition a software center offers
cannot do two of the things the README leads with. The sandbox is a
deliberate choice (`linux/README.md`).

Fix: decide between a Flatpak with `--share=network` (SFTP and pairing
work, and the runtime must ship `ssh`) and keeping the sandbox while saying
so in the AppStream description before installation.

### LIN-09-14: The Linux app cannot be translated

missing feature — medium

Evidence: every string in `linux/src` is hard-coded English. There is no
gettext setup and no `.pot` file, and the AppStream data declares no
languages. The Mac app localizes its strings.

Fix: extract the strings with `xtr` into `po/`, compile them at build time
and ship the catalogs in both packages. About 250 strings.

Acceptance: a German locale shows the window, the editor and the pair menu
in German; a string without a translation falls back to English.

### LIN-09-15: Smaller items seen in the rendered window

usability and performance — low

- The sync confirmation always ends "Replaced and removed files go to the
  archive", for a plan of 102 copies that replaces and removes nothing, and
  never says which way the copies go (`linux/src/preview.rs`, the `message`
  built for **Sync now**). Say it only when the plan archives or removes,
  and name the direction when all copies go one way. Session 10's PR 358 adds
  roots and roles but does not make this sentence conditional or add per-side
  counts, so this item remains open.
- A run started by a schedule reads "Syncing" with no word about what
  started it. A pair saved with a daily schedule began a 16,040-file copy
  the moment it was saved; the editor warns beforehand, the page does not.
- The sidebar tooltip repeats the row's title (`linux/src/main.rs:425`);
  show the two folders, or nothing.
- A pair name is checked for whitespace but saved untrimmed
  (`linux/src/editor.rs:319`).
- Every error dialog is titled "Foldover" (`linux/src/widgets.rs:90-95`);
  the heading should name the failed action.
- IPC reads frames in 4 KiB chunks and rescans from byte 0 after each
  (`crates/foldover-ipc/src/local.rs:17,145-160`), about 256 reads per
  maximum frame. Every client call opens a socket, authenticates and
  handshakes (`crates/foldover-client/src/lib.rs:733-760`), so one resting
  poll is 4 connections and 8 round trips, although the server accepts
  batches. Both are small next to LIN-08-21, which asks for a slower
  cadence. Session 07: using the server's batches needs a session or batch
  API in `foldover-client`. That API is also what would make a status read
  for every pair (PR 350) affordable, since today each read is a
  connection, an authentication and a handshake.
- `foldover_os::computer_name()` falls back to "Mac" on Linux
  (`crates/foldover-os/src/lib.rs:81`). Delivered in open PR 394, which also
  names an unnamed computer "Computer" in discovery and pairing.
- No way to open a pair's folder, or a changed file's location, in the file
  manager; the Mac has "Show in Finder". A `GtkFileLauncher` on the folder
  rows is enough for local roots.
- The change list offers only "Only conflicts" (`linux/src/preview.rs:443`);
  the Mac also narrows by a search over the listed rows and by kind.
- The pair page says when a pair syncs (PR 392) but not when it last did,
  nor how long the last run took. The newest history record has both.
  Session 01: PR 404 shows both in the history dialog; the pair page still
  does not.
- Endpoint health: the page does not say what kind of folder each side is
  (disk, mounted share, SFTP, paired computer), and the waiting state names
  the folder only as A or B (`linux/src/preview.rs:296-299`), without its path or a
  hint to mount the share.
- A folder field takes only a path that starts with `/`: `~/Photos`, a
  pasted `file:///home/…` address and a dropped folder are all refused
  (PR 339 covers pasted paths; LIN-08-25 covers dropping).
- The desktop file has no actions (such as "New pair") and the window takes
  no argument to open on a pair, which a notification would need
  (LIN-02-05).
- Idea: one "Mount and continue" action on the waiting state through
  `gio::Mount`, using the mount source PR 365 now records; the engine's
  `reconnect` hook exists and is unused on Linux.

Covered by earlier entries and confirmed by this pass's screenshots, so not
repeated here: the whole window made insensitive by `Window::perform`
(LIN-08-03), the archive dialog and the fixed-height history dialog
(LIN-08-10), sidebar rows without a status (LIN-08-23), the waiting state
without Cancel (LIN-05-16), window geometry not remembered (LIN-05-14), and
per-pair status, search and Sync all (LIN-02-06, LIN-08-24, LIN-08-26).

## Linux visual hierarchy and recovery pass, 2027-01-02 (r270102-10)

Baseline: initial review at `eba03750`, with each implementation branch cut
from a freshly fetched main, most recently `bee4a7fe`. The pass read the GTK
client, Linux packaging, shared client/protocol/service contracts and UX guides.
The direction was native libadwaita, quiet normal rows, actual paths, the next
safe action and small-window parity, not macOS chrome. It used public source and
synthetic data only. The review host had no Linux GTK display, so local visual,
contrast, frame-time and assistive-technology claims were not made. The UX slop
scanner read zero Rust files and was not evidence either way. Formatting,
shellcheck and documentation checks passed locally. Final GitHub Linux desktop,
Fedora, Rust, deny, shellcheck, documentation and aggregate CI jobs passed for
every PR below; Xvfb is not a human visual or accessibility qualification.

### Open PRs and reconciliation

Every PR was left open and unmerged. Every local session-10 branch was deleted
after its remote branch and PR were confirmed to contain the final revision.
The latest automated review of every final revision reported zero actionable
findings.

| PR | Final | Implementation | Existing work to reconcile |
| --- | --- | --- | --- |
| 336 | `32058d5` | Fresh preview after each review choice, with an honest saved-choice/refresh-failure distinction and one-run Skip coverage | MIMO-10; PR 345 batches choices instead |
| 357 | `83bc2d4` | Retry with the same cursor, Next disabled on error, and generation-checked responses | LIN-08-02 and LIN-05-05; PRs 335 and 372 touch the same pager |
| 358 | `71c157e` | Actual roots/roles and item context in selectable, bounded confirmation details | LIN-08-11, MIMO-19 and LIN-09-15; PRs 346 and 347 touch preview choices |
| 360 | `88b503b` | Overlap/Unverified errors inline, complete warning text, folder focus and error margins | Session 02's PR 337; PRs 369 and 393 touch the same error area |
| 361 | `02f47a4` | Aggregate copy rate and guarded ETA with saturating arithmetic and formatter tests | SOL-05 and LIN-05-08; PRs 334, 359, 373 and 348 |
| 362 | `4c130f5` | Counted kind DropDown, All changes, Clear filter and explicit empty results | LIN-08-22; PR 352 implements the same existing API |
| 363 | `d09f2e5` | Six purpose-sized hicolor icons and the corresponding RPM manifest | LIN-02-14; rendered artwork qualification remains |
| 364 | `e3b681a` | Current GTK/peer/Flatpak documentation, preview-versus-qualification wording and Flatpak lifecycle clarification | Session 09's PR 374 covers overlapping documentation |

Do not merge these sets blindly. In particular, choose or reconcile the choice
flow (336/345), pager (335/357/372), progress (334/348/359/361/373), readiness
and editor errors (337/360/369/393), kind filter (352/362), and documentation
(364/374). The confirmation changes also share `preview.rs` and smoke coverage
with several session-11 PRs.

### Acceptance still needed after the open implementations

- **Choice refresh:** inject a failure after the choice commits but before the
  new preview answers. Preserve the saved choice, show that only the refresh
  failed, and prove the old review token cannot approve the old plan.
- **Pager:** delay an older response until after Retry and verify that it cannot
  replace the newer page or cursors. Close the owning dialog during a request.
  PR 357's synthetic test covers failure/retry/cursor reuse, not every race.
- **Confirmations:** render maximum-length and non-UTF-8 roots at 380px and 200%
  text. Verify selection, scrolling, Cancel and the original revision/token.
  Keep LIN-09-15's conditional archive sentence and per-direction counts open.
- **Readiness:** exercise the complete editor flow and assert that blocking
  warnings issue no create/update RPC and preserve input. Add the accessible
  error relation and live announcement retained in LIN-02-13.
- **Rate and filters:** exercise real progress and every filter across pages at
  narrow width, including zero results and Clear filter. Keep the whole-plan
  summary distinct from the filtered rows. Measure frame/focus behavior under
  LIN-08-16 rather than inferring it from formatter tests.
- **Icons and documents:** inspect small icons in the actual dock, switcher and
  About dialog. Reconcile documentation hunks before merging, then rerun link,
  anchor and lifecycle-wording checks.

### Remaining ideas retained in their owner entries

The following `tmp.md` findings are not lost and are not duplicated as new
Linux-only wish-list items:

| Idea | Owner entries and current boundary |
| --- | --- |
| L10-09 progress rebuilds, scroll and focus | LIN-08-01, LIN-02-15, LIN-05-08 and SOL-06. PR 361 adds text only; PRs 334/348/359 are the in-place alternatives. Measure with LIN-08-16. |
| L10-10 adaptive polling, stale context and error taxonomy | LIN-08-21, LIN-08-09 and LIN-08-13. No implementation from this pass. PRs 351/368/370 are existing recovery alternatives; do not offer a no-op Start action for timeout or protocol errors. |
| L10-11 catalog-wide attention | LIN-08-23 and LIN-02-06. PR 350 is the existing per-pair-status alternative. Evaluate its data cost before adding another API; never download every full preview for a badge. |
| L10-12 Undo availability after Preview/restart | Session 02's open PR 340 already covers this ground. Keep one authoritative can-undo/why-not contract rather than a second status-derived menu. |
| L10-13 complete path search | SOL-04 and LIN-08-06. PR 362 filters kind only and must not be described as path search. |
| L10-14 older archive runs | SOL-08 and LIN-08-08. Item paging and Retry do not provide an archive-run cursor. |
| L10-15 editor hierarchy and hidden nondefaults | LIN-08-04, LIN-02-01, LIN-09-06 and SOL-15. Preserve unexposed options and render long SFTP warnings at small sizes. |
| L10-16 semantic status hierarchy | LIN-08-12, LIN-02-11 and SOL-14. PR 390 is an existing outcome-emphasis alternative; normal rows should stay quiet and every exception needs a noncolor cue. |
| L10-17 small-window and keyboard qualification | LIN-08-12, LIN-08-16 and the LIN-05 keyboard entries. CI smoke does not replace rendered focus, contrast, large-text or screen-reader checks. |
| L10-18 history and archive scanning | LIN-08-10, MUSE-05g, MUSE-25j, MIMO-23, SOL-18 and SOL26-11. Start/end/duration, counts, expiry, run details and cancellable restore remain separate work. |
| L10-19 device hierarchy | LIN-08-14 and LIN-02-04; PR 341 groups paired devices. Preserve one confirmed code/target and explicit sharing scope during polling. |
| L10-20 initial and non-page async states | LIN-08-09 and LIN-05-15; PR 370 is an existing loading/stale-state alternative. Avoid spinner flicker and layout jumps; every failed region needs local Retry without stale publication. |
| L10-21 folder drag and drop | LIN-08-25; PR 356 is the open implementation. A real file-manager drag, identical/nested/non-UTF-8 roots, a third drop and Flatpak document-portal denial remain acceptance items. Do not broaden sandbox permissions without an owner decision. |
| L10-22 rehearsal and receipts | SOL-17, SOL26-21 and LIN-08-17. Use disposable folders, never real roots; receipts come from agent facts, omit paths by default with explicit inclusion, and offer Undo only with authoritative availability. |
| Shared performance, recovery and notifications | SOL-05, SOL-09, SOL-11, MIMO-08, MIMO-11 and SOL26-11 retain in-flight bytes, hardware measurement, durability measurement, events, native alerts and cancellable whole-run restore. |
| Linux service and packaging qualification | F-06, LIN-08-13 and LIN-09-12 retain clean-install lifecycle, update/removal and restart checks. Packaging existence is not clean-host evidence, so F-06 was not removed. |

## Linux distribution, packaging and updates, 2027-01-02 (r270102-04)

Baseline: reviewed at `eba03750`; implementation branches were cut from
`origin/main` at `b5e71d77`, so line numbers in the new entries below refer to
that commit. Scope: how Foldover reaches a Linux computer and stays current —
the release workflow, the Debian, Fedora and Flatpak packaging, the
distributor runbook and its repository script, Linux CI, the release notes and
the Linux guides. The GTK client was not re-reviewed; the earlier Linux
sections own those findings, and the two observations of this pass that none
of them names are kept at the end.

Method: public source, synthetic packages and stand-in payloads only. apt,
dpkg, dnf and rpm behavior was reproduced in disposable Debian 13 and Fedora
45 containers with the repository's own packaging scripts, and apt's inclusion
rule was read from its source (`ftparchive/writer.cc`, apt 3.0.4). No release
was published, no tag pushed, no package installed outside a container. This
host is macOS with no Flatpak, so nothing here rendered a window or built a
Flatpak; the PRs' own CI runs did.

### Open PRs from this pass (implementation evidence, not merged)

| PR | Branch | What it changes | Existing entry advanced |
| --- | --- | --- | --- |
| 396 | `linux/r270102-04-release-downloads` | `release.yml` attaches the Debian package, the Fedora RPM and the Flatpak its qualification run already built. `scripts/release-assets.py` lists the downloads of a version by exact name and refuses anything else before the Mac build. The release notes name the files that are attached. The Flatpak bundle's file name carries the version. The guides say the downloads are x86-64 | none; no Linux download was published before |
| 397 | `linux/r270102-04-apt-release-metadata` | `linux/package-repo.sh` writes an APT `Release` that lists only `Packages` and `Packages.gz`, outside the indexed tree, and installs it with its signature. `scripts/test-package-repo.py` stages a repository twice and checks it through a disposable apt client | none; the defect was not recorded |
| 398 | `linux/r270102-04-flatpak-edition` | The Flatpak's build-time edits of the desktop file and metainfo move to `linux/flatpak-edition.sh`. Each must find its text once or the build stops and the staged file stays as it was | none; the defect was not recorded |
| 400 | `linux/r270102-04-package-lifecycle` | Both Linux CI jobs build an older package and require the current one to be newer (`dpkg --compare-versions`; rpm's own `rpm.vercmp`, because `dnf install` of a file also downgrades to it). They install the older one and the current one over it, require the installed version to be the current one, remove the package, check that its files are gone and a file with content in the person's data directory stays, and install it again | F-06 (package lifecycle in CI; the service lifecycle stays open) |

CI on the latest commit of every PR was green at consolidation: `rust`,
`linux-desktop`, `linux-fedora`, `deny`, `shellcheck`, documentation and the
aggregate `ci` (`macos` is skipped on PRs by design). Automated review:

- **#396** completed two rounds. Round one listed two comments labelled major.
  One was confirmed and fixed in `67751013`: the wildcard after the version
  accepted a pre-release-named Flatpak or RPM for a stable release. The other
  showed that a test fixture named an RPM no script can build; the fixture
  was removed. Round two had zero actionable findings and one minor
  suggestion, declined with reasons on the PR.
- **#397 and #398 have no automated review.** The reviewer failed with HTTP
  429 from the review API on every attempt and was not retried. Read both
  diffs as unreviewed.
- **#400** completed three rounds. The first listed two comments and the
  second one; all three were confirmed and fixed. The steps had not asserted
  that an upgrade happened or that the installed version followed, the
  person's file was empty and checked once, and the Fedora step relied on dnf
  refusing a downgrade, which `dnf install` of a file does not do on Fedora
  45 (reproduced). The third round had no findings.

Read all of this again from the PRs before release.

Overlap warning: all four PRs add to `.github/workflows/ci.yml`, in different
places (the `shellcheck` job after "Release notes regressions", after "Signed
agent launch labels" and at the end of that job; the two Linux jobs' install
blocks). #396 also edits `README.md`, `AGENTS.md`, `linux/README.md` and
`linux/distribution.md`, which open PRs 364 and 374 also touch, and
`scripts/release-notes.py`, beside PR 376's release tooling. Its doc hunks are
limited to the download sentences. Among the four themselves, no pair
conflicts and all four merge cleanly together (`git merge-tree` on their
heads); on the combined tree actionlint reports the same three findings as
`main`, shellcheck passes and the hermetic release and Flatpak tests pass
(14, 7 and 4 tests). Whether they merge cleanly after PRs 364, 374 and 376
land was not tried.

Findings of this pass's review that earlier entries already own are not
repeated: recovery from an agent of another version and the restart after an
update (LIN-08-13; PRs 370 and 351), Debian removal leaving the agent running
(LIN-09-12), the Flatpak without network or background operation (LIN-09-13),
clean-install service qualification (F-06), metainfo releases and identity
(LIN-02-14; PR 376) and the Linux documentation (PRs 364 and 374).

### LIN-04-01: A pre-release tag cannot be released

release correctness — important — needs an owner decision

Evidence: `release.yml` publishes a `vX.Y.Z-suffix` tag as a pre-release and
`scripts/release.sh` accepts one. A release first runs `ci.yml`, whose Linux
jobs hand the Cargo version to the packaging scripts:
`bash linux/package.sh "$version"` (`.github/workflows/ci.yml:80-81`) and
`package-rpm.sh` (`ci.yml:120`). Both accept only
`^[0-9]+\.[0-9]+\.[0-9]+$` and exit 2: `bash linux/package.sh 1.0.0-beta.1`
prints `usage: bash linux/package.sh X.Y.Z`. Since the Linux jobs were added
in PR 331, a pre-release tag fails qualification and nothing is published, the
Mac zip included. No pre-release has been cut (the tags are v0.2.0, v0.3.0 and
v0.3.1), so this has not been met yet.

Fix: decide how each package manager encodes a pre-release, then let both
scripts accept the shape `scripts/version-shape.sh` defines. Debian and RPM
both order `1.0.0~beta.1` before `1.0.0`, and both sort the raw
`1.0.0-beta.1` *after* `1.0.0`, where the hyphen starts the revision
(`dpkg --compare-versions` and `rpmdev-vercmp` on Debian 13 and Fedora 45).
Update every place that derives a package name from the version:
`scripts/build.sh`
(`--install` on Linux), `scripts/release-assets.py` (after #396) and the
guides.

Acceptance: a `vX.Y.Z-beta.1` tag passes qualification and publishes the Mac
zip and three Linux downloads. `apt list --upgradable` and `dnf check-update`
offer `X.Y.Z` to a machine that has the beta and never the reverse. The Mac
update check still keeps stable installs on stable releases (ADR 0045).

### LIN-04-02: A retried repository staging fails without a word

usability and diagnosability — low

Evidence: `linux/package-repo.sh` copies the package into `packages/` before
it writes the indices and signs. If a later step fails, for example because
the signing key needs a passphrase, the package is already staged. The next
run stops at `test ! -e "$deb"`, which prints nothing: a second run with the
same package exits 1 with empty output (reproduced on Debian 13). The RPM
branch has the same shape (`test ! -e "$rpm"`). Nothing in
`linux/distribution.md` explains it.

Fix: say which package is already staged and what to do, or copy the package
last so that a failed run leaves `packages/` as it was.

Acceptance: a run that fails after copying and is repeated either succeeds or
names the staged file and the reason; a run with the next version needs no
manual cleanup.

### LIN-04-03: The RPM channel of the repository script has no test

test gap — low

Evidence: #397 adds `scripts/test-package-repo.py` for the Debian branch of
`linux/package-repo.sh`. The Fedora branch (`rpmsign --addsign`,
`createrepo_c --update --retain-old-md 2`, a detached signature over
`repomd.xml`, `foldover.repo` with both checks enabled) never runs in CI, and
this pass did not run it either: those commands were read, not exercised. The
RPM *package* and its install lifecycle were exercised (PR 400), which is a
different path.

Fix: give the test a Fedora path that stages two RPMs with a throwaway key
and checks them through `dnf` with a private installroot.

Acceptance: CI runs it in the `linux-fedora` job; `repo_gpgcheck` passes for
the staged repository; a modified `repomd.xml` or RPM is refused; both versions
are offered.

### LIN-04-04: No aarch64 Linux packages

distribution — medium

Evidence: both Linux jobs build on x86-64 hosts and name their artifacts
`Foldover-Linux-amd64` and `Foldover-Fedora-x86_64` (`.github/workflows/ci.yml`).
#396 makes the guides say x86-64 where they said "for your architecture".
GitHub offers `ubuntu-24.04-arm` runners, the Fedora build runs in a container
on any host, and the packaging scripts assume nothing about x86-64: this
pass's container runs were arm64.

Fix: build and qualify an arm64 Debian package and RPM in CI and publish them
with each release. #396's exact-name check (`scripts/release-assets.py`) then
needs a set of accepted names per format instead of one, and the release notes
must say which file is for which architecture.

Acceptance: a release carries amd64 and arm64 files for each native package;
an x86-64 computer is never offered the arm64 file by the notes or by `apt`
and `dnf`; `scripts/build.sh app --install` works on an arm64 Linux computer.

### LIN-04-05: The Linux app does not say when a newer release exists

missing feature — medium — needs an owner decision

Evidence: the Mac app checks `github.com/L-K-M/Foldover/releases/latest` when
it opens and from its menu, and links to the release page (ADR 0045). The GTK
app and the CLI have no such check, and `linux/README.md` says standalone
packages never learn about updates: "This project does not yet host a Linux
update repository". After #396 each release carries Linux downloads, so
there is something to point to.

Fix: the same check for Linux, done by the agent through `foldover-net` so
that neither the GTK client nor the CLI makes a network connection, reading
the redirect and, for a pre-release install, `releases.atom` exactly as
`UpdateChecker` does. A quiet line in the main menu or About dialog names the
newer version, opens the release page and says which channel owns updates for
this install: a distributor's repository, a standalone package or a Flatpak.
It never offers to replace the executable (PLAN.md: Foldover never updates
itself).

Acceptance: offline is silent; a stable install is not told about a
pre-release and a pre-release install is; a recorded feed answers each case in
a test; no network code is added to `foldover-gtk`.

### LIN-04-06: The CLI ships without shell completions or a man page

packaging and discoverability — low

Evidence: `foldover --help` is the only documentation of the command line on
an installed system. `linux/stage.sh` installs the binaries, notices, desktop
file, icon and metainfo; neither package nor the Flatpak carries completions
or a manual page, and `linux/README.md` refers readers to `foldover --help`
for pairing by address.

Fix: generate completions for bash, zsh and fish and a man page at build time,
install them under `/usr/share` in `linux/stage.sh` so that all three editions
get them, and list them in the RPM's `%files`.

Acceptance: after `apt install foldover`, `foldover` completes its
subcommands in bash and zsh and `man foldover` prints the page;
`rpm -V foldover` is clean; the page and the help text come from one source.

### LIN-04-07: Release downloads have no checksums

distribution — nice-to-have

Evidence: #396 attaches three more files to each release. Nothing beside the
HTTPS page lets a person check that a download is complete and unaltered, and
the project does not sign the Linux packages (a distributor signs copies for a
repository, `linux/distribution.md`).

Fix: have `scripts/release-assets.py` write a `SHA256SUMS` file for the Mac
zip and the Linux downloads, attach it, and name `shasum -a 256 -c` in the
release notes.

Acceptance: the file lists every attached asset; the notes test checks that
the notes name it; a changed byte in a download is detected by the documented
command.

### LIN-04-08: The Flatpak listing's edits cannot see new wording

follow-up to #398 — low

Evidence: #398 makes each existing edit fail when its text is missing. It is
exact by design: a claim added in *new* words while the old phrases stay (a
list item "Sync with SFTP servers") would still ship in the sandboxed listing.
No such claim exists today.

Fix: give the sandboxed edition its own `<description>` in the repository
instead of deriving it, with a test that the two agree on everything except
the network and background claims; or check the edited listing against a short
list of capabilities the sandbox lacks.

Acceptance: adding a network or unattended-sync claim to
`linux/ch.lkmc.foldover.metainfo.xml` fails the Flatpak build.

### LIN-04-09: Nothing restarts the agent after a package update

owner decision — medium

Evidence: neither package restarts `foldoverd.service` when it is upgraded.
`linux/package-rpm.sh:53-56` says why: "Do not restart an ongoing sync or
apply a preset that enables the agent on installation". The Debian package has
no maintainer scripts at all (`linux/package.sh`). The guides make the person
run `systemctl --user daemon-reload` and `try-restart` by hand
(`linux/README.md`, "Start the native app"). Until then an upgraded package
has a new CLI and window talking to the old agent, which the app reports as a
version mismatch (LIN-08-13; PRs 370 and 351 add the restart in the app).

Fix: decide whether a package update may restart the user agent when it is
idle. If it may, qualify the user-unit restart helpers of `systemd-rpm-macros`
on the supported Fedora and an equivalent trigger for the Debian package on a
real desktop session. A root scriptlet has no supported way to ask the user's
agent whether it is idle, so the app's idle state must decide, not the
scriptlet.

Acceptance: on Debian 13, Ubuntu 24.04 and Fedora 45 with the agent enabled
and idle, an upgrade leaves a running agent of the new version without a new
login. With a sync running, the job finishes or resumes and nothing is lost.
An upgrade while logged out still starts the new agent at the next login.

### Acceptance still needed after the open implementations

- **#396:** the `publish` job on a real tag is the only unexercised path. The
  next release page must list `Foldover-X.Y.Z.zip`,
  `foldover_X.Y.Z_amd64.deb`, `foldover-X.Y.Z-1.fc45.x86_64.rpm` and
  `Foldover-X.Y.Z-x86_64.flatpak`, its notes must name each, and
  `releases/latest` must still resolve for the Mac check.
- **#397 and #398:** no automated review. A person reads both diffs.
- **#400:** the older package is a fixture built from the same binaries. An
  upgrade between two real releases, with a changed unit file, dependencies or
  conffiles, is still a manual check on disposable Debian 13, Ubuntu 24.04 and
  Fedora 45 machines, together with an enabled user service and a running
  sync: F-06 and LIN-09-12.
- **Flatpak edition:** install the bundle #396 publishes on a GNOME computer,
  grant two folders through the portal, and confirm that GNOME Software shows
  no SFTP or scheduled-sync claim and that the agent exits with the window.

### Acceptance matrix for the packaging work

1. Disposable Debian 13, Ubuntu 24.04 and Fedora 45 machines: install, first
   run, enable the service, upgrade while idle, upgrade during a resumable
   sync, remove, install again, with pairs and archives surviving each step.
   PR 400 automates the package-manager part in CI; the service and sync
   parts are manual (F-06, LIN-04-09, LIN-09-12).
2. Flatpak: install the published bundle, grant folders through the portal,
   restart and confirm that the grants and the catalog persist, close the
   window and prove that the agent exits, update through a repository, remove
   and confirm that host files remain.
3. Repository channels: signed APT, DNF and Flatpak repositories over HTTPS,
   checked as a signed-out client; a tampered payload and stale metadata must
   fail; rollback works while old objects remain. #397 covers the APT
   metadata in CI; the rest is manual or LIN-04-03.
4. The release itself: the next tag's page and notes (see #396 above), on a
   stable tag and then on a pre-release tag (LIN-04-01).

### Observations no earlier Linux entry names

Kept from this pass's review. Source evidence at `bee4a7fe`; `linux/src` is
unchanged on `main`.

- **A suspended agent is quieter than a paused schedule.**
  `linux/src/preview.rs:105-112` shows a crash-loop suspension ("The agent
  stopped unexpectedly N times. Syncing is suspended.") as a plain label with a
  plain **Leave safe mode** button, while an ordinary pause right below it uses
  an `adw::Banner`. Fix: give the suspension the banner, or a status page in
  the error style; say what is suspended and what continues; keep one action.
  Acceptance: the state is recognisable at a glance in both widths and without
  color, the action is reachable by keyboard, and LIN-08-13's agent status
  section names the same state the same way.
- **Restoring one archived file closes the list.**
  `linux/src/history.rs:202-224`: after a successful `put_back` the
  archived-files dialog closes and an "Item restored" alert appears, so
  restoring several files means reopening the dialog each time. LIN-05-11
  covers whole runs, not a few chosen files. Fix: keep the dialog open, remove
  or mark the restored row and report the result inline. Acceptance: three
  items can be put back without reopening; a failed one keeps the dialog and
  names the file.

  Session 01: open PR 343 implements this. The dialog stays open, the row
  leaves the list, and an inline report says whether the item went to its
  path or beside a newer file.

## Linux history, archives, restore and undo, 2027-01-02 (r270102-01)

Baseline: reviewed at `eba03750`; the implementation branches were cut from
`origin/main` at `b5e71d77`, which differed from it only in this file. Scope:
the GTK client's history, archive, restore and undo paths, and the preview
choices that decide what a sync keeps. The macOS app was read as a parity
reference and not changed.

Method: public source and synthetic folders only. A private Ubuntu 24.04
container on this macOS host ran a private agent, the GTK smoke and render
probes of every dialog this pass changed, with GTK 4.14.5, libadwaita 1.5.0
and Xvfb, the versions of the `linux-desktop` CI job. Dialogs were rendered
in 990 px and 370 px windows at 100 %, 125 %, 150 % and 200 % text. That
session used DejaVu Sans, no window manager and the light style only, so
typography with Adwaita Sans, the dark style, touch input and a screen
reader were not checked. An agent run outside any window verified the
protocol facts the new entries cite. Each PR pushed after the container
existed, #399 to #404, passed CI's clippy command, the unit tests and the
extended smoke there before it was pushed; #343 relied on its CI run. The
UX slop scanner reads no Rust file and says nothing either way.

### Open PRs from this pass (implementation evidence, not merged)

| PR | Final | Branch | What it changes | Existing entry advanced |
| --- | --- | --- | --- | --- |
| 343 | `d6f02685` | `linux/r270102-01-archive-recovery` | The archive chooser says that archives keep replaced and removed items for 30 days inside their folder, that putting one back returns it to its path or beside a newer file, and that the next sync copies it on. A run offers **Put back all** behind a confirmation that names the folder; the report counts what went back and what went beside, and lists the first failures. Putting one item back keeps the dialog open, drops the row and says where the item went. The report's wording has unit tests. | LIN-02-08, LIN-05-11, SOL-10, and "Restoring one archived file closes the list" under r270102-04 |
| 399 | `5a82d5d2` | `linux/r270102-01-preview-choices` | The Options dialog of a previewed change offers **Archive in A**, **Restore to A** or **Update metadata in A** where it said "Keep A" or "Keep B"; a conflict offers **Keep A’s version** and **Keep B’s version**. The dialog says what the next sync does in the other folder, and a file-versus-folder conflict says why it can only be skipped. The smoke opens each dialog at 380 px and follows the three choices through a sync. | LIN-08-11, MIMO-19 |
| 402 | `da4fb65d` | `linux/r270102-01-undo-remove-copy` | **Undo last sync** says which files come back, that files changed since the sync are left as they are, and that automatic syncs then wait. **Remove pair** says the archives stay in the hidden `.foldover` folder, which Foldover then no longer lists. | MIMO-19 |
| 403 | `d1cc0b93` | `linux/r270102-01-run-archive-link` | A result that archived or recovered files offers **View archived files**, and a history row of such a run offers **Archived files**. The client looks in each folder for the run, opens the one that has it, offers both when both do, and says when nothing is left. The dialog is titled with its folder. | LIN-08-10, LIN-08-17, LIN-02-08 |
| 404 | `e62df670` | `linux/r270102-01-history-times` | History and archive rows say **Today 12:33**, **Yesterday 23:10** or the weekday for the last week, then **29 Dec 2026 11:05**, in the locale's hour cycle and without seconds. A history row adds how long the run took. The dialog is titled **Sync history: Notes & drafts**. | LIN-08-10, MIMO-25j, LIN-09-15 |

CI on the latest commit of every PR was green at consolidation: `rust`,
`linux-desktop`, `linux-fedora`, `deny`, `shellcheck`, documentation and the
aggregate `ci` (`macos` is skipped on PRs by design). Automated review:

- **#343** completed one full review, at `d6f0268`, with zero findings. Its
  first attempt had failed after two minutes and was rerun once at the
  owner's request.
- **#399** completed two rounds. Round one listed one comment labelled major,
  which was right: the conflict explanation also described "Keep both".
  Fixed in `5a82d5d2`. Round two had zero findings.
- **#402** completed one round with zero findings.
- **#403** completed three rounds. Round one listed one comment labelled
  major: the fallback beyond the first thousand listed runs counted an empty
  run folder. Fixed in `6da4371f`. Rounds two and three had zero findings.
  `d1cc0b93` is a correction found while writing LIN-01-01: an undo's row
  linked although it had only restored files.
- **#404** completed one round with zero findings.

Overlap warning, before any two of these are merged:

- **#343 with #384 and #403:** all three change the archive browser in
  `history.rs`. #343 and #384 both add whole-run restore; take one.
- **#399 with #346, #347 and #358:** the same preview rows and confirmations.
  #336 starts a fresh preview after each choice; #399 keeps the plan on
  screen until Preview is clicked and its smoke clicks Preview.
- **#402 with #358 and #340:** the same two confirmations and the Undo entry.
- **#403 and #404** change the signature of `history::show` in the same way
  (one identical hunk) and the same rows as #349, #381 and #390.
- **The smoke:** #399, #402, #403 and #404 each add steps to
  `tests::review_and_sync` in `linux/src/tests.rs`; #399 also changes what
  the first sync archives. Reconcile the test before merging a second one.

### LIN-01-01: Nothing tells a client which runs hold recoverable files

missing features, important: it blocks the archive counts of LIN-08-10 and
limits #403

Evidence: `crates/foldover-service/src/history.rs` copies `result.archive`
into every run that wrote, `Finished` and `Undone` alike, although the
field is documented as set "when it archived anything". In a private agent
run a sync with `archived: 0` still carried an archive name. `archived`
counts the entries a run removed; a run that replaced a file left it in
`.foldover/archive/<run>/` and reported `archived: 0`. `SyncResult` has the
same count and none for replaced entries, and `archive.runs` lists up to a
thousand run folders per side without sizes.

Why it matters: a client cannot mark the runs a person can recover from
without listing each folder's archive. #403 therefore links only runs that
removed or recovered something, and a sync that only replaced files, the
common case, gets no link. History rows cannot show archive counts
(LIN-08-10, MUSE-05g).

Fix: when the agent records a run, count what it left in each archive, as
two counts per side or one count and the sides, adding fields and removing
none. Report the same in `SyncResult`. #403's lookup can then drop its two
`archive.runs` listings. If the type reaches the FFI, regenerate the
bindings.

Acceptance: a run that only replaces one file reports one archived entry on
the replaced side, and history and the pair page link it; a run that
archived nothing reports none and gets no link; `cargo xtask check-ffi`
passes.

Effort: half a day, plus the client change.

### LIN-01-02: A missing archive folder reads as a scan failure

error reporting, low urgency; it forces #403 to list runs instead of asking

Evidence: `archive.items` for a run that a folder does not hold answers
`-32005` with "Metadata scan failed at Some(".foldover/archive/<run>"): No
such file or directory (os error 2)". `crates/foldover-endpoint/src/local.rs`
formats `path: Option<SyncPath>` with `{:?}`, which prints the `Some(..)`,
and the service maps that `ScanError::Io` to `ROOT_UNAVAILABLE`, the code of
an unmounted folder. A name that no folder has gets `-32009`, "No archived
run has that name".

Why it matters: a client cannot tell "this run archived nothing here" from
"the folder is unavailable", so #403 lists up to a thousand runs per folder
instead of asking for the run. A person who meets the message in the CLI
reads Rust debug output.

Fix: map a missing run folder to `UnknownArchiveRun` and `-32009`. Format
`path` as the escaped path, or say "in the folder's archive" when it is
`None`. Add both cases to the service's archive tests.

Acceptance: `foldover archive ID left RUN` prints "No archived run has that
name" for a run held only by the right folder, and the scan message for an
unmounted one; no message shown to a person contains `Some(`.

Effort: under an hour.

### LIN-01-03: Archive and history dialogs keep a fixed height

visual issues and usability, nice-to-have

Evidence: `dialog()` in `linux/src/history.rs` gives every archive and
history dialog 520 by 560 pixels. Rendered with two runs, the history left
380 of 560 pixels empty; with one archived file, about 400. Probes on
libadwaita 1.5.0 showed where the obvious fixes fail:

- `set_follows_content_size(true)` ignores `content-width`: the dialog
  collapsed to 161 pixels wide in a 990-pixel window while its height
  followed the rows.
- A `width_request(500)` on the scrolled window restored the width, but in
  a 370-pixel window it logged "AdwBottomSheet exceeds AdwBreakpointBin
  width: requested 500 px, 370 px available", which the smoke's
  `G_DEBUG=fatal-warnings` turns into an abort.
- Measured after the load, outside any layout pass and with the width the
  body already has, `set_content_height(height.clamp(180, 560))` gave 180,
  429 and 560 pixels for one, six and forty rows at both window widths,
  without a warning.
- The same call from the scrolled window's adjustment `changed` handler,
  which runs during layout, measured the rows wrong and left the dialog at
  180 pixels with clipped rows.

Fix: start the dialog small for its spinner. After each load, and after
each page of `widgets::pages`, measure on idle and call
`set_content_height`. `widgets::pages` needs a hook for later pages. Leave
`follows_content_size` alone, and request no width above the window's.

Acceptance: one, six and forty rows show at 180, 429 and 560 pixels, or the
window's limit; nothing clips; the smoke passes with fatal warnings at 380
and 1000 pixels. Repeat on a newer libadwaita, since Fedora 45 ships one.

Session 07: PR 401's server browser switches between two fixed heights,
300 and 600 pixels, with `set_content_height` called when a state is shown,
never during layout. It rendered without a warning at 1000 and 400 pixels
and under the smoke's fatal warnings.

Effort: half a day.

### LIN-01-04: Alert dialog limits that the preview options met

accessibility and layout; guidance for every `AdwAlertDialog`, while
LIN-08-12 owns the general qualification

Evidence, from rendered probes on libadwaita 1.5.0 with DejaVu Sans:

- Responses share one row only when each fits the widest one in about 520
  pixels: five short responses did, "Keep A’s version" did not. Otherwise
  each response takes a full-width line in a 300-pixel dialog, the first
  response at the bottom. A five-response dialog reads Skip once, Keep
  both, Keep B’s version, Keep A’s version, Cancel from top to bottom.
- At 200 % text in a 370-pixel window a response longer than about 18
  characters is shortened ("Update metadata in A" became "Update
  metadat…"). The explanation scrolls without a cue once heading and
  explanation outgrow the dialog: #399's 106-character conflict text and
  its 98-character copy text under a four-line file name did, its
  81-character update text did not. At 125 % and 150 % everything in #399
  fits.
- Keyboard focus starts on Cancel. Tab moves from Cancel through each
  response and the scrollable explanation and back to Cancel; it never
  leaves the dialog. Up from Cancel reaches the response drawn above it.
- `AdwAlertDialog::set_content_width(520)` before `present` killed the test
  process with SIGSEGV, twice.

Fix: keep responses at or below about 18 characters. Keep an explanation
near 80 characters where its last words matter, fewer under a long file
name, and lead with the sentence a person needs for when the body scrolls.
Widen an alert with shorter text, never with `set_content_width`. Add
#399's not-shortened check to the Sync, Undo and Remove confirmations,
whose bodies run to several sentences.

Acceptance: at 380 pixels no response of any alert is shortened; at 200 %
each confirmation shows its first sentence without scrolling; nothing in
the app calls `set_content_width` on an `AdwAlertDialog`.

Effort: an hour for the check; the shorter texts, as they are touched.

### LIN-01-05: A dialog's first load offers no retry

usability, low

Evidence: `history::show` and `Archive::runs` in `linux/src/history.rs`
print a failed load as a label and nothing else. "The agent took too long
to reply. Refresh before retrying." names a window control that sits behind
the open dialog. PRs 357 and 372 add Retry to the paged rows only.

Fix: make each loader a function that takes the dialog's body and can run
again. On failure show the message and a **Try again** button that clears
the body and calls it, with the title kept.

Acceptance: with the agent's socket removed in the smoke harness, the
history dialog shows the message and the button. Once the agent answers
again, **Try again** lists the runs. The button is reachable by keyboard.

Effort: an hour with its smoke step.

### LIN-01-06: A long Linux sync does not keep the computer awake

missing platform feature, important for laptops

Evidence: `IdleSleepAssertion::take` in `crates/foldover-os/src/lib.rs`
returns `None` off macOS, and every run holds one (`RunAwake`,
`crates/foldover-engine/src/run.rs`). A laptop, or a desktop with an idle
suspend rule, can sleep in the middle of a copy. LX11-25 covers power saver
and metered networks, not sleep.

Fix: on Linux take logind's `Inhibit("idle", …)` for the run, as
`systemd-inhibit --what=idle` does, and keep the file descriptor it returns
open until the run ends. A missing service gives `None`, as today. Under
Flatpak, where that call is not allowed, skip it unless the desktop portal
offers inhibition.

Acceptance: `systemd-inhibit --list` names the running sync and drops it
when the sync ends; closing the lid still sleeps; a system without logind
syncs as today.

Session 07 found the same gap and adds three points. Block only the `idle`
handle, as this entry says: a `delay` lock would protect a run for
`InhibitDelayMaxSec` at most. The Secret Service store in `foldover-os`
already makes D-Bus calls, so the driver layer has a precedent for the
dependency. For the acceptance, set the desktop's idle suspend timeout to a
minute and copy synthetic files for ten.

Effort: half a day.

### LIN-01-07: An undo preview before the sync is undone

novel idea, nice-to-have; it needs a protocol method

Evidence: Undo runs at once after a confirmation that describes the general
rule (#402). The engine already judges every journaled entry against a
fresh observation before it touches a file, and lists what it had to leave
alone (`UndoResult.not_undone`, ADR 0029), but only after the fact.

Fix: add a read-only request that runs that judgement without writing and
answers what Undo would put back, move to the archive and leave alone, bound
to the pair's revision like a preview token. Offer it as a details area in
the Undo confirmation.

Acceptance: a file edited after the sync is listed as left alone and stays;
the counts match the undo that follows; a second request after a change
gives the new plan and the old answer is refused.

Effort: one to two days across the engine, the service and the client.

### Acceptance still needed after the open implementations

- **#343:** render the new copy and the whole-run report at 370 pixels and
  200 % text. The unreachable-SFTP retry path of the original acceptance
  list was not exercised, nor a whole-run restore that fails halfway in the
  real window.
- **#399:** the dark style, Adwaita Sans metrics, a screen reader announcing
  each response, and the stacked conflict responses on a real GNOME session.
- **#402:** a pair name long enough to wrap at 370 pixels in both messages.
- **#403:** the two-folder chooser, for a run that archived in both, was
  neither rendered nor run by the smoke; nor the path beyond a thousand runs
  on a folder; nor a pruned run.
- **#404:** a 12-hour locale, a run that crosses midnight or a clock change,
  and an undo's row.
- All five: the dark style, 200 % text outside the dialogs probed, and touch.

### Remaining ideas retained in their owner entries

The `tmp.md` of this pass is accounted for here and by the entries above.

| Idea | Owner entry and current boundary |
| --- | --- |
| The editor hides safety and performance options | LIN-08-04, LIN-02-09 |
| No search or kind filter in previews | LIN-08-06, SOL-04; PRs 352 and 362 |
| Weak failure presentation | LIN-02-11, LIN-05-10, LX11-30; PRs 381 and 390 |
| Offline and agent-start states | LIN-08-09, LIN-05-15; PRs 368 and 370 |
| Sidebar without operational state | LIN-08-23, LIN-02-06; PR 350 |
| Devices workflow | LIN-08-14, LIN-02-04; PR 341 |
| Hand-built pair menu | LIN-05-13; PR 388 |
| Paging without totals or retry | LIN-08-02, LIN-05-05; PRs 335, 357 and 372 |
| Rebuilds, catalog reloads, the insensitive window | LIN-08-01, LIN-08-03, LIN-08-21, LIN-08-16, LIN-02-15 |
| Pair health glance, sync all, search pairs | LIN-08-23, LIN-08-26, LIN-08-24 |
| Undo that survives Preview and restart | L10-12 under r270102-10; PR 340 |
| One file's versions across runs | SOL-18 and SOL-08; a run cursor comes first |
| Restore impact, what the next sync will copy | #343 says the next sync copies a put-back file on; sizes and the other folder's state need a service answer |
| Completion toasts | MUSE-06b. The Linux window has no `AdwToastOverlay` yet. |
| Archive empty-state education | PR 342; #343 explains retention in the chooser |
| Pair removal copy | Delivered by #402; MIMO-19 |
| Low-power and metered-network policy | LX11-25 |
| Packages, screenshots, login start, translation | LIN-04-04, LIN-02-14, LX11-24, LIN-09-14 |

## Linux agent start, schedules and background outcomes, 2027-01-02 (r270102-07)

Baseline: reviewed at `eba03750`; each change was cut from a freshly fetched
`main`, most recently `b5e71d77`, so line numbers in the new entries refer to
that commit. Scope: how the background agent is started and kept running on
Linux, schedules and pausing, what reaches a person when no window is looking
at the pair that changed, and the SFTP side of the pair editor. The pass read
all of `linux/src`, the Linux launch scripts, the client, IPC, OS, host,
scheduler and automation paths, and the UX review, platform, states/copy and
LLM UI Smells guides. Public source and synthetic folders only.

Method: a private Ubuntu 24.04 arm64 container on this host (GTK 4.14.5,
libadwaita 1.5.0, the CI image's versions) with Xvfb, the real agent, and for
the server browser an `sshd` on loopback. For the GTK changes,
`linux/smoke.sh` ran there before every push, as an ordinary user, and each
changed state was inspected as a screenshot in light and dark style at 1000
and 400 pixels, with real clicks, keys and wheel scrolling. DejaVu Sans stood
in for Adwaita Sans, so typography is not qualified. No Wayland session,
screen reader or large text was used. The recipe is at the end of this
section.

### Open PRs from this pass (implementation evidence, not merged)

| PR | Final | What it changes | Existing entry advanced |
| --- | --- | --- | --- |
| 344 | `aa69171` | **Start agent** reloads the user's systemd units before starting `foldoverd.service`, so a unit installed while the user manager was already running is found on the first try; the start is still attempted when the reload itself is unavailable, and login enablement stays an explicit choice | F-06's first-start step; LIN-08-13 |
| 394 | `b92d777` | A computer that reports no name is **Computer** on Linux instead of **Mac**, in its own name, in discovery sightings and in the pairing hello; the kernel's unset `(none)` counts as unnamed. An announced name drops control characters, bidirectional controls, line and paragraph separators and zero-width spaces, keeping the two joiners scripts and emoji need | LIN-09-15's `computer_name` bullet |
| 395 | `553af6d` | **Pause automatic syncs** in the sidebar is a menu: **For 1 hour**, **For 4 hours**, **Until I resume**, the lengths the Mac offers. The banner says when a timed pause ends. Resuming stays one click and no choice asks for confirmation. The window's snapshot keeps the whole automation status | new ground; LIN-02-12 |
| 401 | `4c9a571` | Each folder row in the pair editor has **Choose Folder A/B on an SFTP server**, a dialog over the existing `endpoint.browse`: the row's address starts it, **Connect** lists the folder, the one above it and the ones inside, a click or Enter opens a folder, **Use this folder** writes the listed folder back. `linux/smoke.sh` starts a loopback SFTP server so CI lists real folders. Not offered in the Flatpak | LIN-02-09 (the SFTP browsing part) |

CI and automated review on the final revision of each:

- **#344**: every job passed (`rust`, `linux-desktop`, `linux-fedora`,
  `deny`, `shellcheck`, documentation, aggregate `ci`). One review round, zero
  actionable findings.
- **#394**: every job passed. Three review rounds. Round one found the
  kernel's `(none)` sentinel, fixed, and raised the name rule, which this pass
  first declined and then applied in a narrower form in round two; round three
  asked for a complete Unicode rule and contextual joiner validation, declined
  with reasons on the PR and recorded as LIN-07-04. Its last round had zero
  actionable findings.
- **#395**: every job passed. One review round, zero actionable findings.
- **#401**: every job passed. The first review failed with HTTP 504 and 429
  from the review API and was not retried; the next one ran. Round two listed
  two comments on the smoke's SFTP server, both confirmed and fixed in
  `6f60dc6b`: the server read the host's configuration, which on the CI image
  includes a file only root can read, and the test's address was exported
  before the server had answered. Rounds three and four brought only minor
  comments, all applied (`40d954d`: the scanned host key must be the one the
  script generated; `4c9a571`: an address that names no computer after
  `sftp://` is refused by the address row). Round five brought one more,
  left open: that check does not cover an empty computer before a port
  (`sftp://:2222/photos`), which the agent still refuses with its own
  message. After two minor-only rounds this pass stopped changing the PR for
  automated review.

Read all of this again from the PRs before release.

What the rendered checks showed for these PRs: the pause menu opens with its
three items and an arrow beside the label, and the banner reads "Automatic
syncs paused for all pairs until 14:52" in both widths. The server browser
starts from the row's address, grows from an address-only dialog to the
listing, keeps the address visible while a 40-folder listing scrolls, and
returns to the compact height with the address focused after a failure. In a
400-pixel window it is a bottom sheet whose title, **Folder B over SFTP**,
fits beside the action. One regression of #401 was found this way after its
first revision was pushed and fixed in 52c4fd4f: opening the enclosing folder
left the address behind, because it was mistaken for one typed meanwhile, and
that kept **Use this folder** disabled. CI's smoke could not see it, because
it had no server to list, which is why #401 gives CI a real one.

Overlap: #395 touches the sidebar's pause control and the paused banner, the
same lines as the open PRs that add Resume to the banner (366) or a status to
sidebar rows (350, 348). #401 touches `folder()` in `linux/src/editor.rs`,
the Folder B part of the smoke test and, with #401's CI change, the install
line of the `linux-desktop` job, which session 04's PRs also add to. #394
merges cleanly with #344; only their changelog lines are shared. Every PR adds
a line under Unreleased, as all open PRs do.

### LIN-07-01: The Flatpak agent is unsupervised once it has started

robustness — medium

Evidence: `linux/flatpak-launch` starts `foldoverd`, waits up to three seconds
for its socket, runs `foldover-gtk` and kills the agent when the window exits.
Nothing watches the agent while the window is open. After a crash the window
shows its offline page, whose sandbox copy says to close Foldover and open it
again; until then every pair in that edition is stopped.

Fix: keep the launcher waiting on the agent it started and restart it a
bounded number of times while the window is open, for example three times two
seconds apart, then leave it stopped. Keep the rule never to signal another
launch's agent. Have the window say that the agent was restarted and offer
Refresh. A crash loop must end in one clear stopped state, not in restarts.

Acceptance: kill the agent under the running Flatpak: the window reports that
it is reconnecting and scheduled syncs resume without reopening; three crashes
within a minute leave one stopped state with the reason; a second launch
neither adopts nor signals the first launch's agent.

### LIN-07-02: Show why automatic syncs wait, and a pause's end wherever it is paused

usability — nice-to-have — partly delivered in open PR 395

Delivered: a pause has a length, and the banner names when a timed one ends.

Evidence for what remains: the window used to keep only `paused` of
`AutomationStatus`; #395 keeps the whole status, but nothing shows
`held_by`. On Linux the field is always empty until LX11-25 lands, because the
power and network sources are stubs. In a window narrower than 740 pixels the
sidebar is hidden while a pair is open, so Resume is not reachable from the
paused banner (LIN-05-09; PR 366 adds it). A pair's own pause (**Pause
schedule**) has no length.

Fix: once LX11-25 reports a hold, show it quietly: "Automatic syncs over the
network wait while this computer's network is expensive" only for a pair that
uses the network, and the low-power hold for every pair. Give a pair's pause
the same three lengths if the engine's pair pause can carry an end time; check
that first.

Acceptance: with a mocked hold, a network pair shows the network sentence and
a local pair does not, both show the low-power one, and nothing animates. A
timed pause ends by itself within one poll of its end time. Resume is
reachable by keyboard from the banner at 400 pixels.

### LIN-07-03: A missing folder on a server is reported as a missing disk

usability and errors — low

Evidence: `endpoint.browse` answers a path that is not on the server with
`ROOT_UNAVAILABLE` (-32005) and "The folder is missing; connect its disk or
share", the wording of a pair's local root: `foldover_engine::browse` turns
`ScanError::RootMissing` into the engine's general error. An unreachable server
answers the same code with another message, so a client cannot tell the two
apart without matching text, which LIN-09-05 and LIN-09-07 rule out. PR 401
shows the sentence after "Couldn’t list this folder." Reproduced on a real
`sshd` in the container.

Fix: give a missing server folder its own message at the engine's browse
boundary, for example "No folder on the server has this address". The CLI, the
Mac picker and the GTK browser then show the same sentence.

Acceptance: browsing a wrong path on a reachable server names the path problem
and no disk or share; an unreachable server keeps its own message; all three
clients show it.

### LIN-07-04: Device names can still be made to look alike

security communication — needs a cross-platform decision

Evidence: after #394 an announced name may still carry what its filter does
not list: default-ignorable code points such as U+2061–U+2064, U+206A–U+206F
and the tag characters U+E0020–U+E007F; blank-looking fillers U+115F, U+1160,
U+3164 and U+FFA0; a joiner where it joins nothing ("Admin" followed by
U+200D); and mixed-script confusables, which no character filter reaches. The
Linux client escapes control characters and bidi overrides when it shows a
name (`widgets::path`), and LX11-18 covers the remaining default-ignorables
there. Trust does not rest on a name: pairing compares a six-digit code and
pins the `DeviceId`.

Fix: decide once for both apps. Either a table-backed rule
(`Default_Ignorable_Code_Point` without U+200C, U+200D, U+FE00–U+FE0F and the
Hangul fillers) applied where a name is received, or a display-time rule per
app. Showing the first digits of the device ID beside each name during
pairing settles identity without chasing confusables.

Acceptance: a synthetic advert carrying each character above renders
distinguishably in Devices on both apps; a Persian name with ZWNJ and an
emoji-sequence name are unchanged; no code path compares names to decide
trust.

### LIN-07-05: Nothing shows the agent's state once the window is closed

missing feature — nice-to-have

Evidence: the GTK application quits when its last window closes (`main.rs`
holds no application and has no indicator). GNOME has no menu-bar item to
mirror the Mac's. Scheduled runs continue in the agent with nothing on screen,
and a failure is learned by reopening the window.

Fix: do not clone the macOS menu bar. Deliver notifications first (LIN-02-05,
SOL-09). If a persistent surface is still wanted, an opt-in StatusNotifier
item that shows working and attention and opens the pair, because Linux
desktops differ in what they show.

Acceptance: as LIN-02-05. Where the indicator is enabled it follows the
catalog's attention states and never shows a stale one; nothing changes for
people who leave it off.

### LIN-07-06: The offline page calls a local service state a network problem

usability — nice-to-have

Evidence: `Window::offline` uses `network-offline-symbolic`, the title
**Connect to Foldover** and a description that mixes starting the agent with
connectivity (`linux/src/main.rs`). A stopped, uninstalled or failed user
service is not a network state. Open PRs 368, 370 and 351 rework this page;
check what they change before touching it.

Fix: an icon and a title for a service that is not running, such as
**Start the background agent**; separate sentences for not running, not
installed and failed, each with its next action beside it.

Acceptance: with the service stopped, uninstalled and failing, the page names
which it is without mentioning a network, and its action fits that state; a
person looking for a Wi-Fi problem finds none suggested.

### LIN-07-07: A revoked Flatpak folder grant can only fail as unreadable

usability — low — extends session 04's acceptance matrix (Flatpak, item 2)

Evidence: the Flatpak reaches folders only through document-portal grants.
The matrix asks to confirm that grants persist across a restart; the other
direction is untested too. A grant revoked in the desktop's permissions
settings, or lost in an update, leaves the pair with a root the agent cannot
read. The page can then say only that the folder waits or could not be read
(LIN-09-15's endpoint health bullet).

Fix: together with LIN-09-15's folder-kind line, say that access to a folder
was granted to Foldover and has been withdrawn, and offer the file picker to
grant it again.

Acceptance: revoke a granted folder in the portal settings on GNOME: the pair
waits, names the folder and how to grant it again, and nothing is written to
the folder until then.

### LIN-07-08: No documented way to remove Foldover's own state

documentation — low

Evidence: `linux/README.md` says removal leaves folders, archives and saved
pairs in place, which is right for data. It does not say where the state is
(`$XDG_DATA_HOME/foldover`, by default `~/.local/share/foldover`) or how to
remove only that: stop and disable the user service, then delete the
directory. Package removal does not disable `foldoverd.service` (LIN-09-12
covers the agent that keeps running).

Fix: document the commands under removal. Package removal never deletes user
data.

Acceptance: following the text on a disposable system leaves no running agent
and no pair catalog, and touches no synced folder.

### Findings of this pass that earlier entries own

Not repeated here. Source evidence at `eba03750`.

| This pass found | Owner entry |
| --- | --- |
| A filter change can show a stale preview page; pager state can follow an old completion | LIN-08-02 (PRs 335, 357) |
| Gentle Linux syncs lower no CPU or I/O priority | LIN-09-09 |
| Linux power and network policy is a stub | LX11-25 |
| Sidebar rows hid the schedule | LIN-08-23; PR 392 |
| No login-start control | LX11-24; LIN-09-08 |
| No Linux notification path; the window reads only the selected pair's status | LIN-02-05; SOL-09; LIN-08-23; L10-11 |
| The agent's systemd lifecycle is thinly integrated | LIN-08-13; LIN-05-15; LIN-09-08; PRs 370, 351 |
| Every typed client call opens a connection, authenticates and handshakes | LIN-09-15's IPC bullet; LIN-08-21 |
| Polling instead of events | MIMO-11 |
| No page cache; first page fetched twice | LIN-08-02; LX11-28 |
| Progress advances in whole files | SOL-05 |
| Recursive inotify cost at large trees | LX11-27; LIN-09-02 |
| No automation settings; no preview search; no per-pair attention state | LIN-09-08; SOL-04 and LIN-08-06; LIN-08-23 and LIN-02-06 |
| AppStream presence; update repository; Flatpak limits | LIN-02-14; LIN-04-05, LIN-04-03 and session 04's acceptance matrix; LIN-09-13 and LIN-04-08 |
| Plain-text outcomes; weak folder identity; dense editor; text-only warnings; pairing orientation; generic look | LIN-02-11; LIN-08-05; LIN-08-04 and SOL-15; LIN-09-06; LIN-02-04 and LIN-08-14; LIN-08-17 |
| Nearby servers in the editor | Not pursued: `network_servers` lists SMB hosts for mounting, not SSH servers; it has no place in an SFTP browser |
| Delight ideas: last-checked line, rehearsal, conflict comparison, pause countdown, attention ordering, notification action, receipt | SOL-16; SOL-17; SOL-13; delivered in #395; MIMO-06h; LIN-02-05; SOL26-21 |

The IPC and progress rows also carry a session 07 note beside the entry
itself (LIN-09-15, SOL-05).

### Rendering the GTK window on this Mac

Other passes recorded that the host could not run the Linux window. It can,
in a container, and `linux/smoke.sh` plus a temporary screenshot test is
enough to inspect a change before pushing it:

1. `colima start --profile <name> --cpu 4 --memory 8 --disk 40 --mount none
   --activate=false --ssh-config=false` gives a private virtual machine and
   leaves the default Docker context and `~/.ssh/config` alone.
2. Build an `ubuntu:24.04` image with `libadwaita-1-dev libgtk-4-dev
   desktop-file-utils libsecret-1-dev dbus-x11 xvfb xauth adwaita-icon-theme
   fonts-dejavu-core librsvg2-common ca-certificates curl build-essential
   pkg-config git python3 openssh-client openssh-server libnss-wrapper
   imagemagick xdotool`, and rustup installed with `--default-toolchain none`
   so that `rust-toolchain.toml` picks the version. Set `CARGO_BUILD_JOBS=2`.
   A cold debug build of the GTK client, the agent and the CLI took about 70
   seconds there.
3. Copy the checkout without `.git` and `target` into the container and give
   the copied files new timestamps, or Cargo keeps the binaries it built
   before. Then `cargo build --locked -p foldoverd -p foldover-cli`, copy both
   binaries to `dist/`, and `bash linux/smoke.sh` (about four seconds under
   Xvfb). Run as an ordinary user, as CI does.
4. For screenshots, append a temporary `#[test] #[ignore]` to
   `linux/src/tests.rs` that follows `review_and_sync`'s setup, drives the
   window, and calls `import -window root file.png` (ImageMagick) at each
   state. `xdotool` supplies real clicks, keys and wheel scrolling;
   `xdotool mousemove X Y sleep 0.4 click 1` is needed for GTK to see a click
   after a move. `adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark)`
   gives libadwaita's own dark style. Do not commit that test; the next copy
   of the checkout replaces it.
5. Delete the profile when done (`colima delete --profile <name>`), which
   removes its image, cache and container.

What this does not qualify: Adwaita Sans (the container falls back to DejaVu
Sans), Wayland, a screen reader, large text, and an installed package's
service.
