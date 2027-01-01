# ADR 0056: Post-write snapshots

Status: Implemented ([plan](../resume-interrupted-runs.md), W2)

## Context

A run stores each side's observation before it writes anything
(ADR 0052), so the stored fingerprint for a file it copies or updates
describes the previous entry. The next run reads each of them again to prove its
version, though nothing changed: after a first sync of a large folder,
the second sync rereads everything the first one wrote. A run continuing
an interrupted one (ADR 0055) rereads everything the stopped run wrote.

The version a write returns comes from the staged temporary file's stat,
before the rename that places it. The local stat key holds the file's
identity and change time, which the rename can change, so that stat
cannot prove the placed file.

## Decision

- **Writes report what they left.** `Endpoint::copy_written` and
  `update_metadata_written` return a `Written`: the stored version and,
  where the endpoint can prove it, the entry as an observation after
  placement would record it. `copy_from` and `update_metadata_from`
  keep returning only the version. A local folder reports one for what
  another local folder sends it, and an SFTP folder for every file it
  receives. A local folder receiving from a server or another Mac
  reports none yet. Another Mac's folder reports none, since the
  serving Mac keeps its own observation of it.
- **Local: a stat after placement.** After the rename, and after the
  previous content is set aside, the endpoint stats the placed path the
  same way a scan does. It confirms the placed regular file's content and
  synced metadata through one checked descriptor before pairing that stat
  with the staged version. Metadata-only writes also confirm the file
  content before recording a fingerprint. When the held destination reports
  different metadata than requested, or the policy transforms mode bits,
  Foldover applies the same policy to a
  private, empty sibling to measure the target’s representation, including
  timestamp rounding. When that representation cannot be verified, the run
  records the completed metadata update, preserves the previous baseline
  and forgets both cached observations so the next run compares fresh
  reads. If an independent edit is found,
  the base keeps the content Foldover wrote or previously verified and the
  next scan reads the edit. Directories and symbolic links report the entry
  the write placed or created.
- **SFTP: one LSTAT after placement.** After a file is written to a
  server, the endpoint lists it once more, in the same round trip as the
  rename ([ADR 0060](0060-sftp-small-files.md)). It reports the observation
  only when the stat carries both size and modification time and yields
  the stored version again; otherwise, or when the request fails, the
  next run reads the file. With ADR 0057, that is what spares a backup
  to SFTP from reading back what it just wrote.
- **Stored with the base.** The engine keeps each reported observation
  whose version equals the version it records, and commits it in the
  same transaction as the base batch (`change_base_observed`). A stale
  revision stores neither. The rows replace the stored ones for those
  paths; the observation stored before the run has already been
  written by then, so it cannot overwrite them.
- **Or nothing stays stored.** The observation stored before the run
  describes what a write replaced. A write that reports no observation,
  or one the engine does not keep, drops the stored row for its path in
  that same transaction, and so do an archive and a move for the paths
  they empty and fill. A stored observation never outlives a write to
  its path: on an SFTP folder, a file placed with its predecessor's
  size and time would pass for it (ADR 0057).
- **Settling is unchanged.** A fingerprint taken within the 3 s racy
  window of the file's modification time is never trusted, and the
  weekly reread still applies, so a copy of a freshly edited file is
  first reused after a confirming read in a later run.

## Consequences

- Confirming a local regular file costs one read at write time. A later
  scan can reuse a matching, settled fingerprint until its periodic reread.
  The first scan after upgrading rechecks local files and directories with
  older fingerprints, which could have recorded an unconfirmed write.
- Moves still report only a version; a moved file is read again by the
  next run.
- **Undo forgets what it writes.** Before an undo batch writes its
  paths, the commit holding its base restores drops their stored
  observations. A put-back renames the archived file into place, which
  keeps its size and time; on an SFTP folder, whose stat holds no change
  time, a surviving row would prove the version the undo replaced.
- An SFTP file's written content is first verified by a read at its
  weekly reread, never at write time: the transfer digest covers the
  bytes sent (ADR 0057).
- Not verified on SMB shares; the device matrix covers APFS, HFS+,
  exFAT and FAT32 for the stat key a scan records, and the post-write
  stat uses the same code.
