# Limitations

What you need to know before trusting a pair with your data.

## Safety nets

- **The first run does not wait for you unless you ask.** A new pair's
  first sync runs its plan like any other, whether you start it or its
  schedule does. A first Sync or Backup run infers no deletions, because
  nothing records what either folder held before; a first Mirror run
  archives what only its target holds, within the deletion fuse. To see
  the plan first, choose Preview Changes before syncing, or turn on
  **Require approval before syncing** in the pair editor
  (`--review required`): then every run, scheduled ones included, stops
  until you approve its plan
  ([ADR 0020](../adr/0020-run-execution.md),
  [ADR 0022](../adr/0022-scheduled-runs.md)).
- **Deletion fuse.** An interactive run stops when a target would lose
  both more than 50 paths and more than 1% of its paths; an unattended
  run stops only when it would lose more than half its paths. You confirm with the exact preview you saw; a
  changed plan needs a fresh review
  ([ADR 0013](../adr/0013-deletion-review-fuse.md),
  [ADR 0020](../adr/0020-run-execution.md)).
- **A suddenly empty folder pauses the run.** If one side holds nothing
  while Foldover remembers content there, archiving on the other side
  waits for your review ([ADR 0020](../adr/0020-run-execution.md)).
- **You can switch those two off.** The deletion fuse and the empty-folder
  stop belong to **Stop unusually large removals** in the pair editor
  (`--removal-protection`), on by default. Turning it off removes both;
  the identity, canary, free-space and lease checks stay
  ([ADR 0020](../adr/0020-run-execution.md)).
- **Identity check.** The first sync writes `.foldover/id` in each
  folder. A missing or different file stops the run, which is how an
  unmounted disk does not look like a mass deletion
  ([ADR 0020](../adr/0020-run-execution.md)). A folder you cannot write
  to cannot hold this file, so read-only folders cannot sync.
- **Canary file.** A pair can name, in the editor, a file it must find
  unchanged in both folders. If the canary is missing or changed on
  either side, the sync stops before anything is written, which
  catches a wrong folder or a disk that never mounted.
  The check compares content only, so a re-touched file still passes,
  and an edited canary blocks every run until it is put back
  ([ADR 0033](../adr/0033-canary-file.md)).
- **A crashing agent stops syncing.** If the background agent stops
  unexpectedly three times in five minutes, it changes nothing until
  you choose Resume Syncing (or run `foldover safe-mode off`): no
  previews, syncs, undo, conflict choices or Put Back, and no folders
  served to other Macs. The app says so and notifies you once
  ([ADR 0008](../adr/0008-agent-health-path.md)).
- **Stopped automatic runs wait for you.** An unattended run that needs
  your approval stays stopped until you sync by hand. The app notifies
  you while it is running; with the app closed, nothing alerts you
  ([ADR 0022](../adr/0022-scheduled-runs.md)).
- **Time Machine skips Foldover's state.** A restored, older state could
  read changes in your folders as deletions to carry over, so it is
  never backed up. A Mac set up from a backup starts without pairs; add
  them again, and preview each one before its first sync
  ([ADR 0009](../adr/0009-pair-state-storage.md)).

## Readiness warnings

While you edit a pair, Foldover warns about sides that will not work as
you might expect. Only the last three below block saving
([ADR 0037](../adr/0037-readiness-warnings.md)):

- A folder another sync engine manages: iCloud Drive, Desktop &
  Documents in iCloud, or a provider folder such as Dropbox.
- A side that cannot keep the extended attributes you chose to sync; an
  SFTP side always warns.
- Two sides that compare names differently, one ignoring case and one
  exact; such names become conflicts to rename.
- A folder that cannot hold Foldover's `.foldover` folder, such as a
  share that refuses names starting with a dot. This one blocks saving:
  such a folder can only be a Backup's target that keeps nothing, where
  replaced files are deleted, not archived, Undo is unavailable, and
  another Mac backing up to it is not noticed
  ([ADR 0040](../adr/0040-backup-targets-without-records.md)).
- A folder that is, holds or sits inside a folder another pair uses.
  Pairs share folders only as the source of a Mirror or Backup, so you
  can back up one folder to several targets, or a folder and one inside
  it separately; a folder any pair writes stays its own
  ([ADR 0047](../adr/0047-shared-one-way-sources.md)). A folder of
  another pair on a disk that is not connected is compared by where it
  would be, and by its identity file should it be mounted elsewhere
  ([ADR 0048](../adr/0048-missing-folders-in-catalog-checks.md)).
- Another pair's folder that is there but cannot be read, say because
  Foldover may not access it: the folders you chose cannot be checked
  against it until it can be read
  ([ADR 0048](../adr/0048-missing-folders-in-catalog-checks.md)).

## Several Macs on one folder

- **One sync at a time.** Every run holds a lease, the file
  `.foldover/lock` inside each folder it writes, from before its first
  write until it ends, so two Macs never write the same folder at once.
  Undo takes the same leases ([ADR 0032](../adr/0032-root-leases.md)).
- **Sources are read freely.** A Mirror or Backup leases its source only
  when it writes there: when you copy a change back into it, or to
  recover what an interrupted write left. Backups of one folder, or of a
  folder another Mac syncs, run at the same time
  ([ADR 0047](../adr/0047-shared-one-way-sources.md)).
- **Waiting, then takeover.** A run that finds another Mac's live lease
  waits with "Waiting for <Mac> to finish syncing these folders…" and
  fails with "<Mac> is syncing this folder" after 150 seconds;
  scheduled runs try again when they next come due, and you are
  notified once
  ([ADR 0047](../adr/0047-shared-one-way-sources.md)). A Mac that crashed or slept
  mid-sync holds its folders for up to two minutes; the next run waits
  that out and takes over ([ADR 0032](../adr/0032-root-leases.md)).
- After a takeover the old holder may still write for up to one beat,
  15 seconds, before it stops; staged writes and archived replacements
  keep that window recoverable ([ADR 0032](../adr/0032-root-leases.md)).
- A run on an SFTP folder opens a second SSH connection for its leases
  ([ADR 0032](../adr/0032-root-leases.md)).

## Moves

- **Moves are found by content.** A file or link moved in one folder is
  renamed in the other when its content is unchanged; one edited as well
  is copied and the old path archived. A renamed folder is created anew
  and its files moved into it
  ([ADR 0042](../adr/0042-moves.md)).
- **Another Mac's folder copies.** Moves toward a folder shared by
  another Mac are still copies and archives.

## Copy speed

- **Four at most, and only on fast disks.** Files copy four at a time
  when both folders are on solid-state disks, mounted shares, SFTP
  servers (up to six sessions each) or other Macs. Spinning disks,
  disks that do not report their kind, and pairs between two SFTP
  servers take one file at a time. Two pairs on one disk each use its
  full count ([ADR 0043](../adr/0043-parallel-copies.md)).
- **Bandwidth limits count file data.** A pair's limit paces the files
  it copies, not folder listings or checksums, and each pair keeps its
  own: two limited pairs together may use twice the rate
  ([ADR 0044](../adr/0044-bandwidth-limit.md)).

## Mac-to-Mac

- **ACLs stay on each Mac.** Their entries name accounts by identifiers
  each Mac assigns itself, so they cannot mean the same on another Mac.
  A new entry gets the access its receiving folder gives new files;
  check access there if you rely on ACLs. Extended attributes, resource
  forks and file flags travel, at most 2 MiB of attributes per entry
  ([ADR 0031](../adr/0031-mac-to-mac.md)).
- **Only the owner syncs.** The Mac that owns a pair reconciles it; the
  other serves its shared folder, and the pair waits while the owner is
  offline ([ADR 0031](../adr/0031-mac-to-mac.md)).
- **The sharing Mac shows shares, not pairs.** It lists the folders it
  shares with each paired Mac, not the other Mac's pairs that use them
  or how their syncs went ([ADR 0031](../adr/0031-mac-to-mac.md)).
- A copy between two Macs' folders relays through your Mac
  ([ADR 0031](../adr/0031-mac-to-mac.md)).
- Agents listen and advertise on IPv4 only. Where multicast is blocked,
  pair by typing the other Mac's address and pairing port
  ([ADR 0031](../adr/0031-mac-to-mac.md)).

## SFTP folders

- **Trust the server.** A process on the server can redirect writes
  outside the selected folder between checks; use SFTP only with servers
  you trust ([ADR 0028](../adr/0028-sftp-endpoints.md),
  [PLAN.md](../../PLAN.md) section 10 item 7).
- Only mode bits and file modification times in whole seconds are kept;
  extended attributes and ACLs are not synced, and a file with a
  resource fork fails to copy
  ([ADR 0028](../adr/0028-sftp-endpoints.md)).
- A file replaced on the server by another with the same size, time,
  mode and owner inside the same second is only noticed at the next full
  read ([ADR 0028](../adr/0028-sftp-endpoints.md)).
- **Backup and Mirror targets are not read in full each sync.** A file
  there whose size, time, mode and owner are unchanged, and that was
  last changed more than an hour before Foldover last read it, is taken
  as unchanged and read again only about once a week. An edit made there
  by something else that keeps all four is found at that read. **Skip
  unchanged SFTP files in every folder** in the pair editor
  (`--remote-stats everywhere`) does the same for the pair's other SFTP
  folders, where such an edit can be overwritten instead of reported as
  a conflict. Foldover compares the server's whole-second modification
  time with the start of its last read on this Mac. At exactly one hour
  it reads again. A server clock at least an hour behind can make a
  recent edit appear old enough to skip. A clock ahead delays reuse
  ([ADR 0057](../adr/0057-sftp-stat-trust.md)).
- **Interrupted uploads from this Mac.** An SFTP folder that keeps
  records can resume a file of at least 16 MiB when its modification
  time and change time were both at least three seconds old at the
  start of the copy. Foldover compares the source's inode, size and
  both timestamps before resuming. A share that reports a stale or
  coarse change time can hide a rewrite that restores the old size and
  modification time. A share clock behind this Mac also shortens the
  three-second margin ([ADR 0058](../adr/0058-sftp-resumed-uploads.md)).
- Only OpenSSH's `sftp-server` is tested; other servers may order
  symlink arguments differently
  ([ADR 0028](../adr/0028-sftp-endpoints.md)).
- Full durability is not available
  ([ADR 0028](../adr/0028-sftp-endpoints.md)).
- A preview or sync reads files on several sessions, so it can open up to
  four SSH connections, plus one for leases. A server that limits
  connections per user may refuse some
  ([ADR 0046](../adr/0046-snapshot-archive-sftp-performance.md)).

## Archives and Undo

- **Archives expire.** Replaced and removed items live in
  `.foldover/archive/<run>/` inside each folder for 30 days, then are
  deleted permanently. That pruning is the only path that deletes data
  ([ADR 0020](../adr/0020-run-execution.md)).
- **Each pair sees its own runs.** A run's folder is named after its
  start time and its pair. Pairs sharing a folder, on this Mac or
  others, each list theirs; another pair's runs there go after 60 days.
  Paired Macs need this version on both; a Mac with an older Foldover
  syncing the same share or server folder neither lists nor prunes the
  new runs until it is updated
  ([ADR 0047](../adr/0047-shared-one-way-sources.md)).
- **Put Back never replaces.** A restored item goes beside an occupied
  path as `name (restored).ext`, then `(restored 2)`; the next sync
  copies it to the other folder like any new entry
  ([ADR 0025](../adr/0025-archive-browser.md)).
- **Archive listings can lag.** Pages after a run's first may be up to 30
  seconds old while a sync runs or when another computer changed the
  archive. Put Back on an item that is gone fails with an error and
  changes nothing
  ([ADR 0046](../adr/0046-snapshot-archive-sftp-performance.md)).
- **Undo covers only the newest run that wrote.** It restores content a
  run created, replaced or archived, but never metadata, which is not
  kept, and never the other folder's side. Entries changed since the
  run, already pruned, or in a folder no longer empty stay and are
  listed ([ADR 0029](../adr/0029-undo.md)).
- **A killed sync costs its last items.** A sync that continues an
  interrupted one is undone together with it. If the agent was killed
  during the first one, by a crash, a power loss, or a logout or restart
  while it synced, the last items that sync wrote, up to about 256, were
  not recorded yet: Undo leaves them as they are, and what the sync
  replaced or removed there stays in its archive. The sync also
  continues only about two minutes after the agent starts, or about
  four for a two-way Sync: for each folder it writes, it first watches
  the lease the killed sync left there for two minutes
  ([ADR 0055](../adr/0055-interrupted-runs.md)).
- Empty folders are not recreated by Undo
  ([ADR 0029](../adr/0029-undo.md)).

## Filters and limits

- **One filter for both sides.** Pair rules and both folders'
  `.foldoverignore` files combine and apply to both folders. An excluded
  entry reads as absent on both sides and is forgotten, not deleted;
  removing the rule makes it appear as new on both sides
  ([ADR 0024](../adr/0024-filters.md)).
- `.foldover`, Foldover temporaries and `.DS_Store` are always excluded
  and cannot be switched off ([ADR 0024](../adr/0024-filters.md)).
- A `.foldoverignore` that is not UTF-8 stops the run
  ([ADR 0024](../adr/0024-filters.md)).
- **Size limit**: a file over the limit in either folder is skipped in
  both. **Age limit**: a file unchanged longer than the limit is skipped
  only when it is old or absent in both folders; editing either side
  makes it sync again ([ADR 0024](../adr/0024-filters.md)).
- **Always Skip** writes an exact-path rule; names that are not UTF-8
  cannot be written and are not offered
  ([ADR 0024](../adr/0024-filters.md)).
- A folder deleted on one side cannot be removed on the other while it
  still holds excluded entries; that removal fails and is reported
  ([ADR 0024](../adr/0024-filters.md)).
- On FAT32 disks, macOS cannot rename a file whose name has accented
  letters while it carries extended attributes, so Foldover cannot
  replace or archive such a file there; the sync reports it and leaves
  it as it is ([ADR 0019](../adr/0019-local-write-primitives.md)).
- AppleDouble sidecar files (`._*`) are skipped on volumes without
  extended attributes, such as exFAT and FAT disks. Elsewhere, including
  shares that do not say, they are left unchanged with a reported error;
  independent files still sync. A `._*` rule excludes them explicitly
  ([ADR 0024](../adr/0024-filters.md),
  `crates/foldover-endpoint/src/local.rs`).

## Conflicts

- **Keep Both** copies Folder B's version beside the original as
  `name (from Folder B, DATE).ext`, then Folder A wins at the original
  path. The copy is written before the next run and stays even if you
  discard the choice ([ADR 0023](../adr/0023-conflict-resolution.md)).
- Keep and skip choices apply only while both sides still match what you
  previewed ([ADR 0023](../adr/0023-conflict-resolution.md)).
- A file/folder type mismatch needs you to resolve it by hand
  ([ADR 0023](../adr/0023-conflict-resolution.md)).
- **Name clashes.** Names that one folder would store as one file, such
  as `Report.txt` and `report.txt` on a case-insensitive Mac volume,
  are a conflict to rename; keeping a side, keeping both or skipping is
  refused, and case folding approximates the filesystem's own tables
  ([ADR 0030](../adr/0030-name-clashes.md)).

## What never syncs

- Sockets, named pipes and device files in local folders. Their paths and
  descendants are skipped in both folders, preserving existing copies.
- Owner and group, creation time, link counts, ctime and inode numbers.
- Directory and symlink modification times.
- Lock and append-only flags; storage flags such as compression and
  data-vault markers.
- System-managed attributes: `com.apple.lastuseddate#PS`,
  `com.apple.macl`, `com.apple.provenance` and `com.apple.rootless`.
- Hard links arrive as independent files.

([ADR 0018](../adr/0018-local-entry-versions.md))

Files and folders iCloud keeps only in the cloud are skipped in both
folders rather than downloaded, and sync once you download them
(Finder: Download Now); a removed local copy is never taken for a
deletion ([ADR 0010](../adr/0010-local-metadata-inventory.md)).

## Watching and schedules

- FSEvents events (inotify on Linux) are hints; each one starts a full
  observation, and "When files change" also verifies hourly
  ([ADR 0022](../adr/0022-scheduled-runs.md)).
- A mounted share only reports changes your Mac makes. On "When files
  change", writes from other computers are found within 5 minutes at the
  share's top level and in recently active folders, and otherwise by the
  hourly check; with an interval schedule, by the next sync. SMB
  notification behavior is unverified
  ([ADR 0002](../adr/0002-change-detection.md)).
- **Interval schedules.** "Every hour" or "Every day" counts from the
  pair's last automatic sync. An interval that ends while the Mac
  sleeps or the agent is off runs once when they are back, counted
  from the pair's last sync of either kind after a restart. The hourly
  check of "When files change" pairs starts over when the agent
  restarts ([ADR 0022](../adr/0022-scheduled-runs.md)).
- **A new scheduled pair can start within seconds of saving it.** A
  daily pair's first sync does not wait for its first scheduled time.
  An interval pair's first sync starts once the agent has been running
  for one interval, and a "When files change" pair's first sync once it
  has been running for an hour. The agent usually has; right after it
  restarts, a new interval pair can wait most of an interval. Turn on
  Require approval before syncing to hold the first sync
  ([ADR 0022](../adr/0022-scheduled-runs.md),
  [ADR 0039](../adr/0039-calendar-schedules.md)).
- A disk that comes back is noticed within 5 seconds for "When files
  change" pairs and within 30 seconds for a scheduled pair that is due
  ([ADR 0002](../adr/0002-change-detection.md)).
- **Daily schedules.** A pair can sync at a time of day on chosen
  weekdays in the Mac's local time zone, like "Weekdays at 18:00" or
  "Every day at 02:30". A schedule missed while the Mac slept or the
  agent was off runs once when they are back, and the time follows
  daylight saving ([ADR 0039](../adr/0039-calendar-schedules.md)).
- **Automatic syncs wait in Low Power Mode** unless "Sync automatically
  in Low Power Mode" is on in Settings. Pairs that reach a folder over
  the network (SFTP, another Mac or a mounted share) also wait while
  the network is expensive or Low Data Mode is on. Syncs you start
  yourself always run, and held pairs run on the first tick after the
  hold lifts ([ADR 0036](../adr/0036-environment-policy.md)).
- **Automatic syncs run gently** unless "Run automatic syncs at full
  speed" is on in Settings. They run one at a time and not beside a sync
  you started, at low priority, and read and copy one file at a time on
  this Mac's own disks. Large automatic syncs between local disks take
  longer, several times longer while other apps use the disk heavily;
  those over the network keep their parallel transfers. Syncs you
  start yourself always run at full speed
  ([ADR 0054](../adr/0054-gentle-automatic-syncs.md)).
- **A paused pair waits until you resume it.** Pause Pair holds that pair's
  automatic syncs: interval and calendar schedules, file changes, a folder
  coming back and catch-up when the agent starts all wait. Preview Changes
  and Sync Now still run and do not lift the pause; a sync already running
  continues until you stop it. Changes made while paused are recorded and
  run after you resume ([ADR 0022](../adr/0022-scheduled-runs.md)).
- A local folder Foldover once mounted from a share keeps counting as
  network use until a sync observes it on plain disk again
  ([ADR 0036](../adr/0036-environment-policy.md)).

## Updates

- **Check for Updates…** in the app menu asks GitHub for a newer release;
  the app also checks once when it opens. A newer release shows a message
  with a link to its download page
  ([ADR 0045](../adr/0045-github-update-check.md)).
- Updating is manual: download the release, replace the app and run the
  documented `xattr` activation again, then open Foldover: it restarts
  the embedded agent from the new bundle, which macOS does not do on its
  own ([ADR 0045](../adr/0045-github-update-check.md)).
- Nothing in the app verifies the download; the release page over HTTPS
  is the only authenticity check, so download only from the official
  repository's releases page.

## Not yet

Planned in [PLAN.md](../../PLAN.md) but not implemented:

- **Name mapping between spellings.** Folders that compare names
  differently turn clashing spellings into conflicts to rename; mapping
  one spelling onto the other is not implemented, so two folders whose
  files differ only in Unicode spelling show conflicts until one is
  renamed ([ADR 0030](../adr/0030-name-clashes.md)). New names on SFTP
  servers are written composed
  ([ADR 0041](../adr/0041-composed-names-on-sftp.md)).
- **SFM names.** Characters Windows forbids, which a Mac stores on SMB
  shares as private-use characters, are not decoded or flagged.
- **FSEvents replay after remount.** Replay is a hint only; a remount or
  a changed store identity forces a full rescan, and replay continuity
  is unproven ([ADR 0002](../adr/0002-change-detection.md)).
- **Per-volume capability probing.** Foldover does not yet test what a
  chosen folder can store before the first write; unsupported metadata
  fails the entry instead of being predicted
  ([ADR 0005](../adr/0005-metadata-fidelity.md),
  [ADR 0017](../adr/0017-filesystem-feature-declarations.md)).
- **Verified write fidelity beyond APFS.** exFAT, physical disks and
  network volumes are untested write targets
  ([ADR 0019](../adr/0019-local-write-primitives.md)).
