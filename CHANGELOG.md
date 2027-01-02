# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- The Linux desktop preview lets you set up local, mounted and SFTP folder
  pairs, review changes, resolve conflicts, sync, undo and restore archived
  files. The GNOME window shows which way each file will travel and keeps
  the sync controls visible in long previews.
- Fedora 45, Debian 13 and Ubuntu 24.04 packages include the desktop app,
  CLI and an optional systemd user service. GNOME Software can show
  Foldover’s icon and description.
- Pair Linux computers and Macs on the local network, compare the code on
  both screens and choose which folders to share. Native Linux builds keep
  their device identity in the login keyring.
- The Linux pair page and sync history open the files a sync archived
  straight from its result or history row, also when it only replaced
  files. They say which folder holds them, and history counts the replaced
  versions as archived.
- A Flatpak preview syncs folders you choose while the app is open.
  Distributors can prepare signed DNF, APT and Flatpak repositories for
  updates through the desktop software manager.
- Sync results and history say how many files a sync left in each folder’s
  archive, including the earlier versions it replaced. `foldover history`
  prints them as `archived_in`. Runs recorded before this change have none.

### Fixed

- On Linux, the **When files change** schedule no longer starts repeated
  syncs just because Foldover reads a folder.

## [0.3.1] - 2027-01-01

### Changed

- Syncs with an SFTP server wait less for each small file. In a test with a
  10 ms round trip, a first copy of 400 files took 5 seconds instead of 11,
  and reading them again 1.5 seconds instead of 4. Every check before, during
  and after a copy stays (ADR 0060).

### Fixed

- During a sync, Foldover shows progress right away and waits two seconds
  before estimating copy speed and time left. The estimate now uses
  fractions of a second to avoid jumps at each whole second.
- If Foldover renames a file but cannot copy its metadata, the next sync
  can retry the metadata change without reporting a false conflict.

## [0.3.0] - 2026-12-27

### Fixed

- Local syncs detect independent changes to a file’s contents or permissions
  made just after Foldover copies it or updates its metadata.
- Backup and Mirror pairs keep their per-file baseline, scan caches and undo
  journal on the target instead of filling the Mac's Application Support
  folder. Existing records migrate on the next preview or run, with local
  records retained until the target checkpoint is verified. Cleanup then
  reclaims the emptied local database and replaces large upgrade backups with
  a compact recovery copy. Undo on these targets follows write order even if
  the clock moves backward between runs. Two-way pairs and the explicit option
  to keep no Foldover records on a Backup target continue to use local state.
- Undo restores interrupted syncs in write order even after clock changes or
  repeated edits to one file. If a person has put a file back, restarting Undo
  keeps their version. When older records cannot establish the order of
  related changes, Undo leaves the files and their archives available.
- Undo reverts a pair's first sync that stopped before it finished, for
  example because you cancelled it. It refused with "This pair has no
  sync to undo: its newest sync changed nothing or was undone", although
  that sync had copied files. Each sync now records which folders it
  wrote, so Undo still refuses another disk mounted in their place. A
  first sync that stopped under an earlier version cannot be undone, and
  Undo now says so (schema v34, ADR 0029).
- Enabled menu-bar actions use full-contrast text and icons instead of
  looking disabled. Unavailable sync actions remain dimmed.
- Database upgrades keep one completed recovery backup instead of leaving a
  full copy after every attempt. Failed and interrupted backup copies are
  removed, and a successful upgrade removes superseded upgrade backups.
- "Every hour", "Every day" and other interval schedules count time the
  Mac spends asleep and time the background agent is off. An interval
  used to count only awake time and start over whenever the agent
  restarted, so an "Every day" pair on a Mac that sleeps at night ran
  about every third day, and never on one restarted daily. A missed
  interval now runs once when the Mac wakes or the agent starts.
- The limitations guide and the README no longer say that a pair's first
  sync always waits for your review. It has run like any other since
  Require approval before syncing became a setting; both now say so and
  describe that setting and Stop unusually large removals.
- Release notes list the release's changes: releasing moves the
  changelog's Unreleased entries under the new version. The 0.2.0 notes
  said only "See CHANGELOG.md."
- A sync that leaves both conflicts and failed items says so in one
  notification. It used to mention only the conflicts.
- Use This Folder in the SFTP folder browser takes the highlighted row
  when that row is Enclosing Folder, as it does for a listed folder.
- The setup guide no longer says nothing changes until you sync: a pair
  with a schedule starts by itself.
- A result whose total is smaller than the rows it lists can no longer
  quit the app.
- A daily schedule's time reads as your Mac's clock shows it, such as
  "Weekdays at 6:00 PM", in the pair editor, the inspector and the pair's
  summary. It was always written as "18:00", beside a time picker that
  followed the Mac's 12-hour clock.
- A "When files change" pair whose sync takes longer than an hour no
  longer starts its hourly check again the moment that sync ends. The
  hour now counts from when the pair's last preview or sync ended
  (ADR 0054).
- Removing a pair answers at once, however many files it tracks. It used
  to time out on large pairs and grey out Edit Pair and Remove Pair; the
  agent now deletes the pair's records in the background (ADR 0053).
- A paired Mac can no longer leave a shared folder's lock unreadable by
  writing an oversized lease record; the sharing Mac refuses it.
- An agent reply too large for one message answers its request with that
  reason. The app and the CLI used to see only "Agent closed before its
  response".
- A Mac advertising pairing on port 0 is ignored instead of being listed
  as open for pairing.
- Interrupted SFTP uploads resume read-only files and apply the pair's
  current permission settings, including the server's defaults when
  permissions are ignored. Archive pruning preserves unrelated files
  in the server's partial-upload directory.
- A copy to an SFTP server that stops because the connection broke off
  is reported as a failed write. It used to say the source changed since
  the preview.
- Recovery leaves interrupted writes in place when their folder could
  not be scanned, and still recovers them in readable folders.
- The pair editor shows the option to skip unchanged SFTP files only when it
  changes how the selected folders are checked. Swift clients using the
  previous pair-options initializer again get target-only checks by default.

### Changed

- A large file copied from this Mac to an SFTP server continues where
  it stopped if the sync is cancelled, the Mac restarts or the agent
  stops, instead of starting over. Foldover keeps the part the server
  confirmed in the server folder's `.foldover/partial` and sends only
  the rest, as long as the file on this Mac has not been written since
  (ADR 0058).
- A Backup or Mirror to an SFTP server no longer reads every file in the
  target on every sync. A file there that has not changed size, time,
  permissions or owner, and was last changed more than an hour before
  Foldover last read it, is taken as unchanged; each is still read again
  about once a week. Sources, two-way folders and targets whose records
  stay with the source are read in full as before, unless you turn on
  Skip unchanged SFTP files in every folder in the pair editor, or pass
  `--remote-stats everywhere` (local protocol 25, schema v33, ADR 0057).
- The sync after one that copied files into a folder on this Mac, or
  into a Backup or Mirror on an SFTP server, no longer reads those files
  again to check them: the sync that writes a file records it as it
  landed. This spares the second sync of a large
  new backup, and a sync continuing one the agent stopped during, from
  rereading everything already copied (ADR 0056).
- Automatic syncs run gently by default: on this Mac's own disks they use
  at most one processor core, instead of keeping several busy for minutes
  and setting off macOS's CPU warning for foldoverd. They run one at a time
  and wait while a sync you started runs. They run at low priority, and read
  and copy one file at a time on this Mac's own disks. Syncs over the
  network keep their parallel transfers. Large automatic syncs between
  local disks take longer, several times longer while other apps use the
  disk heavily; turn on "Run automatic syncs at full speed" in
  Settings, or run `foldover automation effort full`, to use the whole
  Mac. Syncs you start yourself always run at full speed (local protocol
  23, ADR 0054).

### Added

- A sync that stops because the background agent stopped, for example at a
  restart, now shows as interrupted instead of the pair reading Ready, and
  continues by itself as soon as nothing holds it, without waiting for its
  next scheduled time or for you. A sync you started continues as yours:
  it still stops to ask before removing more than 50 items and 1% of a
  folder, or whenever the pair requires review, and it waits for you if
  you changed the pair's settings meanwhile. Choose Don't Resume in the
  sidebar's menu, or run `foldover sync ID --cancel`, to decline it;
  previewing or undoing the pair also keeps it from continuing by
  itself. Undo after the continued sync reverts both parts, not only the
  one after the restart. Where the agent was killed during the sync, by
  a crash, a power loss or a restart, Undo leaves the last items that
  sync wrote, up to about 256, which nothing had recorded yet. "Skip in
  the next run" choices now survive a restart. A sync that keeps
  crashing the agent stops continuing by itself after two attempts, and
  its pair's schedule waits with it until you sync, preview or dismiss
  the pair (local protocol 24, schema v32, ADR 0055). A schedule also
  waits if your interrupted sync's settings changed or the agent cannot
  verify its previous stop. If the agent cannot read interrupted runs at
  startup, it reports the database error before starting any sync.
- Pause Pair and Resume Pair, in the sidebar's menu and the Pair menu, and
  `foldover pairs pause|resume ID`: a paused pair's automatic syncs wait
  until you resume it, while Sync Now still works.

## [0.2.0] - 2026-11-06

### Fixed

- A sync's time left counts a part second as a whole one, so the folded
  sheet and the status text no longer say "about 0 s left" while data is
  still copying.
- A sync with nothing previewed on the sheet now folds a whole page:
  one started by a schedule, the menu bar or Sync Now, or one under way
  when the window opens. The sheet no longer shrinks to its folder
  labels, with the progress in a card at the top of a bare field.
- Comparing a folder on another Mac ends on its full count of items. The
  count no longer stops at that Mac's last progress update, or at zero
  when its scan finishes before the first one.
- Pair edits save during a preview or sync and apply to subsequent runs.
  The current job keeps its original settings and finishes normally.
- Editing a pair's folders re-subscribes its change watchers. Peer scan
  counters cannot claim unbounded work in a scan, however many reports
  they send.
- Put Back All reserves the archive through its reload and shows recovery
  activity. Periodic health probes keep pair commands enabled.
- Unicode spelling preparation counts aliases once, and preview rows are
  cached across renders and searches.
- Remote requests, including archive listings, get longer client timeouts.
  Read timeouts invite retry; saves retain the uncertain-commit warning.
- A comparison another Mac refuses, for example because it paused syncing,
  says why instead of reporting that the Mac answered out of order.
- The menu-bar pair list scrolls while commands remain reachable. Its
  error captions are bounded and selectable, and busy pairs offer Stop.

- Unreadable or changing files, folders and ambiguous AppleDouble sidecars
  no longer stop independent, safe copies. Preview and sync results list
  errors with readable paths; affected branches stay unchanged in both
  folders and retry next sync. Archive retention still runs after a partial sync.

- Agent connection checks time out and keep Turn On available. Starting and
  restarting show their own status, and Turn On also repairs an agent that
  rejects an updated app's handshake.

- Sockets, named pipes and device files no longer stop local scans, so a
  home folder containing 1Password's daemon socket can sync. These paths
  are skipped in both folders, preserving existing copies.

### Changed

- A sync's progress on the folded sheet names its stage: Comparing,
  Syncing, Waiting or Stopping. While comparing it counts the items
  checked, instead of a percentage that fell back when Folder B was
  listed and restarted at 0% when copying began; the percentage appears
  once the plan is known, with the changes made, data copied, speed and
  time left on separate lines; a spinner, not a bar, shows the count is
  still climbing. A wait for another Mac shows an hourglass instead of
  the word "Pressing". A preview with nothing listed on the sheet counts
  the same way while comparing.

- Home-folder comparisons avoid repeatedly reopening the same ancestors
  while protecting Foldover's state directory.
- CLI syncs with unresolved conflicts and no failures now exit with
  status 4 instead of 0. Partial `--put-back-all` restores exit with
  status 1 instead of 0 and still print the restore report as JSON.
  Failed items stay archived; sync failures take precedence over conflicts.

- The app is laid out like a Mac app: pairs in a sidebar with their
  status, the selected pair's folders, plan and a table of planned
  changes in the middle, and an inspector for the selected change, the
  pair's settings and its recent syncs. Preview, Sync Now and Stop sit in
  a customizable toolbar and a new Pair menu (⌘R, ⌘S, ⌘.), with every
  other command in the menus, context menus and the Delete key.
  [Using the app](docs/guide/using-the-app.md) lists them.

- The archive opens in its own window per pair instead of a sheet, so it
  can stay open while you work, and puts back several items at once.

- The pair editor, Settings and the menu bar extra are more compact and
  fit small screens; the pair editor's Save button is always visible.

- The pair editor shows both folders side by side, with the sync mode
  and direction between them.

- Info buttons keep optional guidance out of the pair editor, Settings,
  inspector and archive browser, with setup steps and tradeoffs on demand.

- A pair or shared folder may be your home folder — or any folder that
  holds Foldover's state directory. The state directory is left out of
  scans, refused to reads, writes and paired Macs, and protected from
  removals or replacements of the folders above it; its own bookkeeping
  writes never count as changes. A root inside the state directory is
  still rejected.

- Check for Updates… and the check the app makes when it opens now ask
  GitHub for the newest release and link to its download page instead of
  updating in place; the Sparkle updater and its signing keys are gone.
  A beta install hears about the next beta — and the stable release that
  ends the line — while a stable install is only ever told about stable
  releases. Version strings now follow strict semantic versioning:
  leading zeros such as `1.02.3` are rejected by the release pipeline
  and by the update check.

- Time Machine no longer backs up Foldover's state on this Mac: a
  restored, older state could carry stale deletions over. A Mac set up
  from a backup starts without pairs.

### Added

- New home-folder Backups start with editable cache exclusions. Trash,
  logs, Xcode DerivedData and developer download caches can be added
  explicitly; existing pairs keep their current rules.
- The app ships the license notices of its bundled Rust crates and the
  Rust standard library in `Contents/Resources` as
  `Third-Party-Notices.txt` and `Rust-Licenses.html`.
- CLI help, live `sync ID --progress`, complete filtered preview listings
  with `--changes [KIND]`, and bounded concurrent `sync --all`.
- Agent-measured copy throughput and ETA, labeled progress indicators,
  sidebar freshness tints and relative archive dates.

- Edit › Undo reverses the last Sync Now from the window, named after
  its pair. Edit › Find filters the list of changes, Edit › Copy copies
  the selected change's path, and Space shows its file in Quick Look.
  The window remembers the selected pair and whether the inspector is
  shown.

- The Pair menu also pauses and resumes automatic syncs and reviews the
  conflicts a sync left, which only buttons offered before.

- A pair can limit how fast it copies, in megabytes per second, so a
  large sync leaves room on the network for everything else.

- Files copy four at a time between solid-state disks, mounted shares,
  SFTP servers (over several sessions) and other Macs. Spinning disks,
  disks that do not say what they are, and pairs between two SFTP
  servers still take one file at a time.

- A file moved or renamed in one folder is moved the same way in the
  other instead of being copied again and archived; the preview lists it
  as a move, and Undo moves it back. Folders on another Mac still copy.

- The pair editor browses folders on an SFTP server, so you can walk to
  the folder to sync instead of typing its path.

- Names reach SFTP servers in composed Unicode (NFC), as Linux and
  Windows expect, even from a disk that stores them decomposed, and
  Foldover finds a server's file in either spelling.

- A background agent that stops unexpectedly three times in five minutes
  pauses all syncing instead of crashing again and again; the app shows
  why and notifies you, and Resume Syncing (or `foldover safe-mode off`)
  starts again.

- A Backup can go to a folder that cannot hold Foldover's `.foldover`
  folder, such as a share that refuses names starting with a dot, once
  you choose to keep nothing there: files replaced in it are deleted,
  not archived. The pair editor says when a folder refuses it.

- `scripts/build.sh --install` installs the app it built into
  `/Applications`, quitting and reopening a running Foldover, which
  restarts the background agent so both use the new build.

- "When files change" catches up on changes made while the agent was
  not running, syncs after 5 minutes of nonstop changes, and checks
  shares and SFTP servers for other computers' changes every 5 minutes.
  It now waits for 10 seconds of quiet instead of 5.

- Simulation over in-memory folders that act like the file systems
  Foldover meets: names that ignore case or are stored decomposed,
  2-second times, two-step replaces, a full disk, and writes that start
  failing mid-run. Each night it runs 100,000 random histories.

- At start, "When files change" replays each local folder's file event
  history from when the pair was last quiet, and syncs only folders
  that changed while the agent was not running.

- Signature moments: drop one or two folders on the window's sidebar or
  empty detail to start a pair with them; the pair editor shows a
  sentence that says what the pair will do and rewrites itself as you
  change settings; a search field narrows the preview's change list; and
  a finished sync offers a card to review the conflicts it left or undo
  what it changed.

- Guides: what each folder kind can do, setting up NAS shares and SFTP
  servers, and current limitations.

- Servers nearby: the pair editor lists the SMB file servers Bonjour
  finds on your local network, and Connect opens one in Finder's
  Connect to Server so you can mount a share and pick it. The same list
  prints as JSON lines with `foldover servers`.

- Pair two Macs: open pairing on one, connect from the other, and
  confirm the same six-digit code on both (`foldover peers`). Revoking a
  Mac forgets it. Syncing folders between paired Macs comes next.

- Readiness warnings while you edit a pair (also `foldover pairs
  check`): a folder another sync engine manages (iCloud Drive, Desktop &
  Documents in iCloud, or a provider folder such as Dropbox), a side
  that cannot keep the extended attributes you chose to sync, and two
  sides that compare names differently, one ignoring case and one exact.
  Warnings never block saving.

- Pair two Macs: open pairing on one, pick it on the other from the Macs
  found on your network, and confirm the same six-digit code on both
  (Settings › Mac-to-Mac, or `foldover peers`). Share folders with a
  paired Mac there, and pick them in the pair editor with Another Mac…. Forgetting a Mac revokes
  it. Share a folder with a paired Mac (`foldover shares`), and list what
  a paired Mac shares with yours (`foldover peers shares`). A pair's
  folder can be one a paired Mac shares (`peer://DEVICE/SHARE`): syncs
  run through that Mac, which stages, verifies and archives in its own
  folder, and "When files change" pairs run when that folder changes.
  Tags, Finder info and other extended attributes, resource forks and
  file flags travel between Macs.

- A large copy over the network that breaks off, from another Mac or an
  SFTP server, continues where it stopped the next time it runs. Copies
  from SFTP servers read each file once instead of twice.

- VoiceOver reads pairing codes digit by digit and says which setup
  steps are done.

- Quick Look a change's file from the preview list with Space or its
  context menu. Preview with ⌘R and stop a running sync with ⌘.

- Check for Updates… in the app menu. Updates arrive through Sparkle, and
  each one must carry the release key's signature.

- Two Macs never sync the same folder at once: a sync waits while
  another Mac's sync of that folder is running, and takes over from one
  that stopped responding for two minutes.

- Names that one folder would store as one file, such as `Report.txt`
  and `report.txt` on a case-insensitive Mac volume, are a conflict to
  rename instead of failing on every sync.

- Live progress while comparing and syncing: items checked, changes made
  and bytes copied, with a progress bar in the app.

- Per-item overrides in a preview: copy a change the other way, restore an
  item a sync would archive, or skip a change for one sync.

- Undo the last sync: what it created moves to the archive, and what it
  replaced or archived comes back. Anything changed since is left as it is
  and listed. Automatic syncs then wait until you sync again.

- Require approval before syncing, a pair setting that is off by default
  (`--review required`): with it on, every sync, a pair's first and its
  scheduled ones included, shows its preview and writes nothing until
  you approve that plan. Without it, a pair's first sync runs like any
  other, and a scheduled pair can start it by itself.
- Stop unusually large removals, a pair setting that is on by default
  (`--removal-protection`): it holds the deletion limits and the
  suddenly-empty-folder stop, and turning it off removes both.
- A folder that is suddenly empty no longer empties its partner without
  review, however few files it held.
- A sync stops at once when a folder's disk or share goes away or is
  swapped mid-run, instead of failing file by file.

- The Mac stays awake while a preview scans or a sync runs; sleeping on
  purpose still works.
- Native app icon from the supplied artwork, at every macOS asset size.
- Keychain-backed peer identity loading, with stable certificate fingerprints,
  exclusive creation and explicit storage failures; agent integration is pending.
- Peer transport driver: pinned QUIC/TLS connections, six-digit pairing
  codes and live-connection revocation. Mac-to-Mac sync integration is pending.
- SFTP folders: either side of a pair can be `sftp://host/path`, reached
  with your SSH keys and configuration, with the same staging, archive and
  conflict rules as local folders.
- NAS shares that went away are mounted again before a sync, with the
  password saved in the Keychain and no dialog.
- Pause automatic syncs for an hour, four hours or until resumed, from the
  menu bar, Shortcuts or `foldover pause`; the pause survives restarts.
- Automatic syncs wait while Low Power Mode is on, unless "Sync
  automatically in Low Power Mode" is on in Settings
  (`foldover automation low-power run`), and syncs that reach folders
  over the network wait while the network is expensive or Low Data Mode
  is on. Syncs you start yourself always run.
- Every previewed change can be listed, 100 at a time, and filtered to
  copies, updates, archives or conflicts.
- Skip large files: a size limit per pair, in the editor and as
  `--max-size MEGABYTES`; a file over it in either folder is skipped in both.
- Skip old files: an age limit per pair, in the editor and as
  `--max-age DAYS`; a file is skipped while unchanged that long in both
  folders, and syncs again once edited.
- Canary file: name a file a pair must find unchanged in both folders, in
  the editor and as `--canary PATH` (`none` clears it). If the file is
  missing or changed on either side, the sync stops before writing
  anything, catching a wrong folder or a disk that never mounted.
- First-run guide: turn on the agent, create a pair, preview and sync.
- A folder macOS refuses to share (Documents, external volumes) now says
  to allow Foldover in Full Disk Access; Settings opens that list.
- Always Skip on a preview row adds a filter rule for exactly that path.
- Previews show how much data a sync copies, in total and per file.
- Shortcuts actions: Sync Pair and Preview Pair, answered with what changed.
- Settings window with "Open Foldover at login", so the menu bar icon and
  notifications are there after a restart.
- Keep Both for files changed in both folders: Folder B's version is
  saved beside the file as "name (from Folder B, date)".
- Automatic syncs wait for a disconnected disk or share instead of failing,
  and resume once it is back.
- Run history: each pair's last 100 syncs with their outcome and counts,
  shown in the app and printed by `foldover history`.
- Archive browser: list each folder's archived syncs and put items back,
  one at a time or a whole sync at once, beside the current version when
  the original path is taken.
- Free-space gate: a sync stops before writing when a folder's disk cannot
  hold the files copied to it plus a 256 MiB reserve.
- Releases: pushing a version tag publishes the ad-hoc-signed app as a GitHub
  release with install instructions.
- Menu bar: every pair's status with Sync and Sync All; notifications when an
  automatic sync needs approval, fails, or leaves conflicts.
- Daily schedules: a pair can sync at a time of day on chosen weekdays in
  the Mac's local time zone, like "Weekdays at 18:00" or "Every day at
  02:30". Choose Daily in the pair editor and set the time and days, or
  use `--schedule daily@18:00:mon-fri`. A schedule missed while the Mac
  slept or the agent was off runs once when they are back.
- Filters: gitignore-style rules per pair and in `.foldoverignore` files,
  applied to both folders so excluded files are never deleted.
- Sync when files change: pairs set to "When files change" watch both
  folders and sync after 5 seconds of quiet, plus hourly.
- Faster repeat syncs: files whose complete stat is unchanged since the last
  observation are not reread.
- Conflict resolution: keep A or keep B for a previewed file conflict; the
  other version is archived, and choices expire if either side changes again.
- Automatic sync on an interval, set per pair in the app or with
  `--schedule`; it starts after the first manual sync and stops instead of
  asking when deletions need approval.
- 30-day archive retention: archive folders are named by run start time,
  and runs older than 30 days are deleted after each completed sync.
- Preview and Sync Now in the app, with the change list, results, cancellation
  and a confirmation before archiving many items.
- Sync from the command line: `foldover sync ID` previews and runs as agent
  background jobs, with deletion approval and cancellation.
- Folder identity check: the first sync writes `.foldover/id` into both
  folders, and later runs stop if either is missing or different, such as an
  empty folder left at the path of an unmounted disk.
- Sync runs in the engine: observe, plan, gate deletions, copy and archive in
  safe order, and commit the base in revision-bound batches; previews list
  every change, conflict and blocked path.
- Endpoint operations that execute one planned change: copy, metadata update
  and removal, each verifying both sides against the preview first and
  returning the stored version; leftover temporaries are reported and archived.
- Local write primitives: staged copies placed by atomic no-replace or
  exchange renames, archive-by-rename, metadata applied per pair policy and
  durability; nothing is unlinked except empty folders and unplaced copies.
- Per-pair options in the app, CLI and agent API: sync modification times,
  extended attributes and permissions independently, and choose standard or
  power-loss-safe durability. IPC protocol version 3.
- Per-pair base storage (state schema v2) with revision-bound atomic updates;
  root changes and pair removal discard it.
- Canonical local entry versions: content (data plus resource fork, or link
  target) and a digest of the metadata categories a pair syncs (modification
  times, extended attributes, permissions), observed for whole trees.
- Held-volume filesystem feature declarations, with explicit supported,
  unsupported and unreported states; operation fidelity remains separately gated.
- Bounded held-root xattr/resource-fork digests, native ACL observations and
  stat fidelity fields, with cancellation and explicit unsupported metadata errors.
- Revision-checked pair removal in the app and CLI, including offline pairs,
  while preserving endpoint folders and files.
- Held-root macOS volume UUID observations, with physical-device ancestry and
  validated attribute replies; mount-continuity/readiness integration remains pending.
- Explicit non-materializing LaunchAgent policy, with native process/thread/child
  inheritance fixtures; account-backed File Provider verification remains pending.
- Enforced macOS non-materializing thread policy around filesystem traversal
  and hashing, isolated behind audited driver bindings and native tests.
- Shrinking property tests for hierarchy-aware planning over independently
  edited raw-byte trees, with persisted failure seeds.
- Deterministic tree-plan candidates, with hierarchy validation, conflicted-branch
  blocking, per-target deletion review and cancellation; no execution API yet.
- Exact interactive/unattended deletion-review thresholds, with validated
  counts and finite-model boundary checks; execution integration remains pending.
- Darwin dataless-file observations, with explicit scan/hash refusal for known
  placeholders and no inferred residency on other platforms.
- Native pair sidebar, folder selection and revision-checked settings editor,
  with paged loading through UniFFI and preserved drafts on save failures.
- Authenticated local pair create/read/update APIs, paged lists and CLI commands,
  with cross-pair/state-root overlap checks and revision-checked updates.
- Bounded BLAKE3 reads of observed local data forks, with cancellation,
  no-follow access, change detection and protected endpoint paths.
- Mutual installed-code authentication for private macOS IPC, bound to kernel
  audit tokens, Hardened Runtime and a process-pinned verified bundle.
- Streaming local folder metadata inventory, with protected internal paths,
  cancellation and explicit errors for changed or unsupported entries.
- Typed local pair configuration and SQLite WAL persistence, with exclusive
  agent-owned writer locks, compatibility guards, migration backups and revision checks.
- Health-only background agent, typed Unix-socket client, `foldover status`,
  native registration/status controls, and embedded ad-hoc-signed helpers.
- Read-only local metadata access through held directory handles, with
  no-follow traversal, exact name/link-target bytes and identity-based root-overlap checks.
- Validated root-relative sync paths that preserve exact name bytes and
  reject traversal, rooted paths and ambiguous components.
- Three-way entry classification for Sync, Mirror and Backup, with
  per-side metadata baselines and finite-model safety checks.
- Competitor research and the product plan ([#1](https://github.com/L-K-M/Foldover/pull/1)).
- Fleet conventions: README, AGENTS.md, CLAUDE.md, the GLM review
  workflow and documentation checks ([#2](https://github.com/L-K-M/Foldover/pull/2)).
- P0 foundations: Rust workspace with crate skeletons and a layer check,
  macOS app skeleton bridged to the core through UniFFI, build and release
  scripts, CI.

### Fixed

- The background agent starts again after the app is replaced: Foldover
  registers it anew when it opens as a changed build, when a status check
  finds it unreachable while turned on, and Turn On does when the agent
  does not answer. macOS kept the agent registered to the previous build
  and would not start the new one, so it stayed unavailable ("Connection
  refused").

- Files synced to a network share no longer get macOS's quarantine
  mark (Gatekeeper's note that a file was downloaded) written there,
  nor do files in a pair that syncs permissions but not extended
  attributes, where copying the ACL carried it.

- A folder holding files iCloud keeps only in the cloud no longer stops
  every sync: those files and folders are skipped in both folders until
  you download them, and never taken for deletions.

- An edit that kept a file's size and modification time is found within
  a week: each file's content is read again at least weekly, spread
  over the week, instead of only when its size or time changes.

- Syncing to disks formatted HFS+ (Mac OS Extended), exFAT or FAT32
  works: every copy to them failed with "Operation not supported".

- A file copied to a folder that stores names decomposed, such as an
  HFS+ disk, no longer makes the next sync rename it on the other
  folder.

- A name in conflict now blocks copying its other Unicode or case
  spelling into a folder that stores both as one file; the copy landed
  on the conflicted file.

- Folders on exFAT and FAT disks no longer stop with an AppleDouble
  error: the `._` files macOS keeps there for extended attributes are
  skipped, as the attributes travel with their files.

- A canary file kept unchanged for longer than the pair's age limit no
  longer stops every sync as if it were missing. Filters that leave out
  the canary are refused when you save the pair, and a `.foldoverignore`
  file that does is named as the cause.

- A large copy that arrived whole but could not be placed, because the
  file it replaces changed meanwhile or its metadata could not be set,
  keeps its data; the next attempt no longer fetches it again.

- A copy to another Mac whose source changed partway no longer waits
  forever for that Mac; asking another Mac gives up after 30 seconds.
- Stopping a share asks first, since pairs on the other Mac that use it
  stop syncing.

- Keep the agent running when a client disconnects before authentication.
