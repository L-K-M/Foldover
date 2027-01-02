use std::cmp::Ordering;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

mod compact;
mod cursor;
mod device;
mod history;
mod hold;
mod interrupted;
mod journal;
mod migration_backup;
mod mounts;
mod pause;
mod paused;
mod pending;
mod read_view;
mod removal;
mod settings;
mod share;
mod skip;
mod starts;
mod target_catalog;
pub use cursor::WatchCursorRow;
pub use device::DeviceRow;
pub use history::HistoryRow;
pub use interrupted::{InterruptedRow, RunEnd};
pub use journal::{JournalChange, JournalRow, JournalRun};
use migration_backup::create as backup;
pub use mounts::MountRow;
pub use pause::PauseRow;
pub use read_view::{BaseBlob, ReadView, ReadViewError, SnapshotBlob};
pub use removal::Purge;
pub use settings::AutomationSettingRow;
pub use share::ShareRow;
pub use skip::SkipRow;
pub use starts::{AgentStart, PreviousStop, RunMarker};
pub use target_catalog::{TargetCatalogRow, TargetJournalEffect};

const APPLICATION_ID: i64 = 0x464f4c44; // FOLD
const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;
const DIRECTORY_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;
const PERMISSION_BITS: u32 = 0o777;
const DATABASE_NAME: &str = "state.db";
const WRITER_LOCK: &str = "writer.lock";
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(target_os = "macos")]
const BACKUP_EXCLUSION: &str = "com.apple.metadata:com_apple_backup_excludeItem";
/// The binary property list of the string "com.apple.backupd", as
/// `tmutil addexclusion` writes it.
#[cfg(target_os = "macos")]
const EXCLUDED_BY_BACKUPD: &[u8] = b"bplist00_\x10\x11com.apple.backupd\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x1c";
/// How long an open waits for the writer lock, and how often it tries: a
/// child process this one starts holds a copy of the lock's descriptor
/// until it runs its program, which a busy machine can stretch.
const WRITER_WAIT: Duration = Duration::from_millis(500);
const WRITER_RETRY: Duration = Duration::from_millis(20);
/// Whether the pair has any conflict choices to spend. One seek per
/// transaction, so an empty resolution table costs nothing per row.
const HAS_RESOLUTIONS: &str = "SELECT EXISTS(SELECT 1 FROM resolution WHERE pair_id=?1)";
/// Stored rows fetched per keyset page when replacing a snapshot side. This
/// bounds both the owned rows held during the merge and the writes applied
/// before the next page read.
const SNAPSHOT_PAGE: usize = 256;
const PAIR_COLUMNS: &str = "id, revision, name, left_root, right_root, mode, modification_times, extended_attributes, permissions, durability, schedule, schedule_minutes, filters, size_limit, age_limit, canary, schedule_time, schedule_days, records, bandwidth_limit, review_policy, removal_protection, remote_stats";
// Step N upgrades schema N-1 to N. Steps are append-only: never edit one
// that has shipped, because existing databases already ran it.
const MIGRATIONS: [&str; 37] = [
    SCHEMA_V1, SCHEMA_V2, SCHEMA_V3, SCHEMA_V4, SCHEMA_V5, SCHEMA_V6, SCHEMA_V7, SCHEMA_V8,
    SCHEMA_V9, SCHEMA_V10, SCHEMA_V11, SCHEMA_V12, SCHEMA_V13, SCHEMA_V14, SCHEMA_V15, SCHEMA_V16,
    SCHEMA_V17, SCHEMA_V18, SCHEMA_V19, SCHEMA_V20, SCHEMA_V21, SCHEMA_V22, SCHEMA_V23, SCHEMA_V24,
    SCHEMA_V25, SCHEMA_V26, SCHEMA_V27, SCHEMA_V28, SCHEMA_V29, SCHEMA_V30, SCHEMA_V31, SCHEMA_V32,
    SCHEMA_V33, SCHEMA_V34, SCHEMA_V35, SCHEMA_V36, SCHEMA_V37,
];
const SCHEMA_V1: &str = "
CREATE TABLE state_meta (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    minimum_reader INTEGER NOT NULL CHECK(minimum_reader > 0)
) STRICT;
INSERT INTO state_meta VALUES (1, 1);
CREATE TABLE pair (
    id BLOB PRIMARY KEY NOT NULL CHECK(length(id) = 16 AND id != zeroblob(16)),
    revision INTEGER NOT NULL CHECK(revision > 0),
    name TEXT NOT NULL CHECK(length(trim(name)) > 0 AND instr(name, char(0)) = 0),
    left_root BLOB NOT NULL CHECK(length(left_root) > 0 AND substr(left_root,1,1) = x'2f' AND instr(left_root,x'00') = 0),
    right_root BLOB NOT NULL CHECK(length(right_root) > 0 AND substr(right_root,1,1) = x'2f' AND instr(right_root,x'00') = 0),
    mode TEXT NOT NULL CHECK(mode IN ('sync','mirror-left','mirror-right','backup-left','backup-right')),
    CHECK(left_root != right_root)
) STRICT;
";
// Last-synced versions per pair and path; see foldover-state for encoding.
const SCHEMA_V2: &str = "
CREATE TABLE base_entry (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    path BLOB NOT NULL CHECK(length(path) > 0 AND substr(path,1,1) != x'2f' AND instr(path,x'00') = 0),
    left_version BLOB NOT NULL,
    right_version BLOB NOT NULL,
    PRIMARY KEY (pair_id, path)
) STRICT, WITHOUT ROWID;
";
// Per-pair options; existing pairs get the defaults.
const SCHEMA_V3: &str = "
ALTER TABLE pair ADD COLUMN modification_times TEXT NOT NULL DEFAULT 'sync' CHECK(modification_times IN ('sync','ignore'));
ALTER TABLE pair ADD COLUMN extended_attributes TEXT NOT NULL DEFAULT 'sync' CHECK(extended_attributes IN ('sync','ignore'));
ALTER TABLE pair ADD COLUMN permissions TEXT NOT NULL DEFAULT 'ignore' CHECK(permissions IN ('sync','ignore'));
ALTER TABLE pair ADD COLUMN durability TEXT NOT NULL DEFAULT 'standard' CHECK(durability IN ('standard','full'));
";
// Endpoint identities recorded on a pair's first sync; unknown until then.
const SCHEMA_V4: &str = "
ALTER TABLE pair ADD COLUMN left_identity BLOB CHECK(left_identity IS NULL OR length(left_identity) = 16);
ALTER TABLE pair ADD COLUMN right_identity BLOB CHECK(right_identity IS NULL OR length(right_identity) = 16);
";
// Unattended sync interval in minutes; NULL syncs only when asked.
const SCHEMA_V5: &str = "
ALTER TABLE pair ADD COLUMN schedule TEXT NOT NULL DEFAULT 'manual' CHECK(schedule IN ('manual','every','changes'));
ALTER TABLE pair ADD COLUMN schedule_minutes INTEGER CHECK(schedule_minutes IS NULL OR schedule_minutes BETWEEN 1 AND 10080);
";
// Conflict choices bound to the versions a person saw; NULL means absent.
const SCHEMA_V6: &str = "
CREATE TABLE resolution (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    path BLOB NOT NULL CHECK(length(path) > 0 AND substr(path,1,1) != x'2f' AND instr(path,x'00') = 0),
    keep TEXT NOT NULL CHECK(keep IN ('left','right')),
    left_version BLOB,
    right_version BLOB,
    PRIMARY KEY (pair_id, path)
) STRICT, WITHOUT ROWID;
";
// Each side's last observation, to skip rereading unchanged entries.
const SCHEMA_V7: &str = "
CREATE TABLE snapshot_entry (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    side TEXT NOT NULL CHECK(side IN ('left','right')),
    path BLOB NOT NULL CHECK(length(path) > 0 AND substr(path,1,1) != x'2f' AND instr(path,x'00') = 0),
    fingerprint BLOB NOT NULL,
    version BLOB NOT NULL,
    PRIMARY KEY (pair_id, side, path)
) STRICT, WITHOUT ROWID;
";
// Exclusion rules, one per line.
const SCHEMA_V8: &str = "
ALTER TABLE pair ADD COLUMN filters TEXT NOT NULL DEFAULT '' CHECK(instr(filters, char(0)) = 0);
";
// Finished runs; times are milliseconds since the Unix epoch.
const SCHEMA_V9: &str = "
CREATE TABLE run_history (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    started_ms INTEGER NOT NULL CHECK(started_ms >= 0),
    finished_ms INTEGER NOT NULL CHECK(finished_ms >= started_ms),
    trigger TEXT NOT NULL CHECK(trigger IN ('manual','scheduled')),
    outcome TEXT NOT NULL CHECK(outcome IN ('completed','cancelled','needs_approval','failed')),
    copied INTEGER NOT NULL CHECK(copied >= 0),
    updated INTEGER NOT NULL CHECK(updated >= 0),
    archived INTEGER NOT NULL CHECK(archived >= 0),
    recovered INTEGER NOT NULL CHECK(recovered >= 0),
    conflicts INTEGER NOT NULL CHECK(conflicts >= 0),
    failures INTEGER NOT NULL CHECK(failures >= 0),
    archive TEXT,
    message TEXT,
    PRIMARY KEY (pair_id, started_ms)
) STRICT, WITHOUT ROWID;
";
// Files larger than this many bytes are skipped; NULL means no limit.
const SCHEMA_V10: &str = "
ALTER TABLE pair ADD COLUMN size_limit INTEGER CHECK(size_limit IS NULL OR size_limit > 0);
";
// Automatic syncs are paused while the row exists; NULL pauses until resumed.
const SCHEMA_V11: &str = "
CREATE TABLE automation_pause (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    until_ms INTEGER CHECK(until_ms IS NULL OR until_ms >= 0)
) STRICT;
";
// Where each side's network share is mounted from, e.g. smb://nas/Photos.
const SCHEMA_V12: &str = "
ALTER TABLE pair ADD COLUMN left_mount TEXT CHECK(left_mount IS NULL OR length(left_mount) > 0);
ALTER TABLE pair ADD COLUMN right_mount TEXT CHECK(right_mount IS NULL OR length(right_mount) > 0);
";
// Files unchanged for more than this many days in both folders are skipped.
const SCHEMA_V13: &str = "
ALTER TABLE pair ADD COLUMN age_limit INTEGER CHECK(age_limit IS NULL OR age_limit > 0);
";
// Preserve the parent and its references while allowing typed SFTP locators.
const SCHEMA_V14: &str = "
CREATE TABLE pair_next (
    id BLOB PRIMARY KEY NOT NULL CHECK(length(id) = 16 AND id != zeroblob(16)),
    revision INTEGER NOT NULL CHECK(revision > 0),
    name TEXT NOT NULL CHECK(length(trim(name)) > 0 AND instr(name, char(0)) = 0),
    left_root BLOB NOT NULL CHECK(length(left_root) > 0 AND instr(left_root,x'00') = 0 AND
        (substr(left_root,1,1) = x'2f' OR (length(left_root) > length('sftp://') AND substr(left_root,1,length('sftp://')) = CAST('sftp://' AS BLOB)))),
    right_root BLOB NOT NULL CHECK(length(right_root) > 0 AND instr(right_root,x'00') = 0 AND
        (substr(right_root,1,1) = x'2f' OR (length(right_root) > length('sftp://') AND substr(right_root,1,length('sftp://')) = CAST('sftp://' AS BLOB)))),
    mode TEXT NOT NULL CHECK(mode IN ('sync','mirror-left','mirror-right','backup-left','backup-right')),
    modification_times TEXT NOT NULL DEFAULT 'sync' CHECK(modification_times IN ('sync','ignore')),
    extended_attributes TEXT NOT NULL DEFAULT 'sync' CHECK(extended_attributes IN ('sync','ignore')),
    permissions TEXT NOT NULL DEFAULT 'ignore' CHECK(permissions IN ('sync','ignore')),
    durability TEXT NOT NULL DEFAULT 'standard' CHECK(durability IN ('standard','full')),
    left_identity BLOB CHECK(left_identity IS NULL OR length(left_identity) = 16),
    right_identity BLOB CHECK(right_identity IS NULL OR length(right_identity) = 16),
    schedule TEXT NOT NULL DEFAULT 'manual' CHECK(schedule IN ('manual','every','changes')),
    schedule_minutes INTEGER CHECK(schedule_minutes IS NULL OR schedule_minutes BETWEEN 1 AND 10080),
    filters TEXT NOT NULL DEFAULT '' CHECK(instr(filters, char(0)) = 0),
    size_limit INTEGER CHECK(size_limit IS NULL OR size_limit > 0),
    left_mount TEXT CHECK(left_mount IS NULL OR length(left_mount) > 0),
    right_mount TEXT CHECK(right_mount IS NULL OR length(right_mount) > 0),
    age_limit INTEGER CHECK(age_limit IS NULL OR age_limit > 0),
    CHECK(left_root != right_root)
) STRICT;
INSERT INTO pair_next (id,revision,name,left_root,right_root,mode,modification_times,extended_attributes,permissions,durability,left_identity,right_identity,schedule,schedule_minutes,filters,size_limit,left_mount,right_mount,age_limit)
    SELECT id,revision,name,left_root,right_root,mode,modification_times,extended_attributes,permissions,durability,left_identity,right_identity,schedule,schedule_minutes,filters,size_limit,left_mount,right_mount,age_limit FROM pair;
DROP TABLE pair;
ALTER TABLE pair_next RENAME TO pair;
UPDATE state_meta SET minimum_reader=max(minimum_reader,14) WHERE singleton=1;
";
// The newest writing run's operations per pair, so it can be undone;
// history rows for undos; and pairs whose automatic syncs wait after one. Older agents would keep a stale journal and
// cannot read undo rows, so they may no longer open this database.
const SCHEMA_V15: &str = "
CREATE TABLE run_journal (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    run TEXT NOT NULL CHECK(length(run) > 0),
    seq INTEGER NOT NULL CHECK(seq >= 0),
    path BLOB NOT NULL CHECK(length(path) > 0 AND substr(path,1,1) != x'2f' AND instr(path,x'00') = 0),
    side TEXT NOT NULL CHECK(side IN ('left','right')),
    action TEXT NOT NULL CHECK(action IN ('create','replace','metadata','archive')),
    version BLOB NOT NULL,
    base_left BLOB,
    base_right BLOB,
    CHECK((base_left IS NULL) = (base_right IS NULL)),
    PRIMARY KEY (pair_id, run, seq)
) STRICT, WITHOUT ROWID;
CREATE TABLE run_history_next (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    started_ms INTEGER NOT NULL CHECK(started_ms >= 0),
    finished_ms INTEGER NOT NULL CHECK(finished_ms >= started_ms),
    trigger TEXT NOT NULL CHECK(trigger IN ('manual','scheduled','undo')),
    outcome TEXT NOT NULL CHECK(outcome IN ('completed','cancelled','needs_approval','failed')),
    copied INTEGER NOT NULL CHECK(copied >= 0),
    updated INTEGER NOT NULL CHECK(updated >= 0),
    archived INTEGER NOT NULL CHECK(archived >= 0),
    recovered INTEGER NOT NULL CHECK(recovered >= 0),
    conflicts INTEGER NOT NULL CHECK(conflicts >= 0),
    failures INTEGER NOT NULL CHECK(failures >= 0),
    archive TEXT,
    message TEXT,
    PRIMARY KEY (pair_id, started_ms)
) STRICT, WITHOUT ROWID;
-- Pairs whose automatic syncs wait for a person, e.g. after an undo.
CREATE TABLE automation_hold (
    pair_id BLOB PRIMARY KEY NOT NULL REFERENCES pair(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
INSERT INTO run_history_next SELECT * FROM run_history;
DROP TABLE run_history;
ALTER TABLE run_history_next RENAME TO run_history;
UPDATE state_meta SET minimum_reader=max(minimum_reader,15) WHERE singleton=1;
";
// Macs this agent paired with (ADR 0031); the ID is the device's
// certificate fingerprint. Older agents ignore the table.
const SCHEMA_V16: &str = "
CREATE TABLE device (
    id BLOB PRIMARY KEY NOT NULL CHECK(length(id) = 32),
    name TEXT NOT NULL CHECK(length(trim(name)) > 0 AND instr(name, char(0)) = 0),
    paired_ms INTEGER NOT NULL CHECK(paired_ms >= 0)
) STRICT, WITHOUT ROWID;
";

// Pair sides may be folders paired Macs share (peer://device/share); older
// readers would refuse them.
const SCHEMA_V18: &str = "
CREATE TABLE pair_next (
    id BLOB PRIMARY KEY NOT NULL CHECK(length(id) = 16 AND id != zeroblob(16)),
    revision INTEGER NOT NULL CHECK(revision > 0),
    name TEXT NOT NULL CHECK(length(trim(name)) > 0 AND instr(name, char(0)) = 0),
    left_root BLOB NOT NULL CHECK(length(left_root) > 0 AND instr(left_root,x'00') = 0 AND
        (substr(left_root,1,1) = x'2f' OR (length(left_root) > length('sftp://') AND substr(left_root,1,length('sftp://')) = CAST('sftp://' AS BLOB)) OR
         (length(left_root) > length('peer://') AND substr(left_root,1,length('peer://')) = CAST('peer://' AS BLOB)))),
    right_root BLOB NOT NULL CHECK(length(right_root) > 0 AND instr(right_root,x'00') = 0 AND
        (substr(right_root,1,1) = x'2f' OR (length(right_root) > length('sftp://') AND substr(right_root,1,length('sftp://')) = CAST('sftp://' AS BLOB)) OR
         (length(right_root) > length('peer://') AND substr(right_root,1,length('peer://')) = CAST('peer://' AS BLOB)))),
    mode TEXT NOT NULL CHECK(mode IN ('sync','mirror-left','mirror-right','backup-left','backup-right')),
    modification_times TEXT NOT NULL DEFAULT 'sync' CHECK(modification_times IN ('sync','ignore')),
    extended_attributes TEXT NOT NULL DEFAULT 'sync' CHECK(extended_attributes IN ('sync','ignore')),
    permissions TEXT NOT NULL DEFAULT 'ignore' CHECK(permissions IN ('sync','ignore')),
    durability TEXT NOT NULL DEFAULT 'standard' CHECK(durability IN ('standard','full')),
    left_identity BLOB CHECK(left_identity IS NULL OR length(left_identity) = 16),
    right_identity BLOB CHECK(right_identity IS NULL OR length(right_identity) = 16),
    schedule TEXT NOT NULL DEFAULT 'manual' CHECK(schedule IN ('manual','every','changes')),
    schedule_minutes INTEGER CHECK(schedule_minutes IS NULL OR schedule_minutes BETWEEN 1 AND 10080),
    filters TEXT NOT NULL DEFAULT '' CHECK(instr(filters, char(0)) = 0),
    size_limit INTEGER CHECK(size_limit IS NULL OR size_limit > 0),
    left_mount TEXT CHECK(left_mount IS NULL OR length(left_mount) > 0),
    right_mount TEXT CHECK(right_mount IS NULL OR length(right_mount) > 0),
    age_limit INTEGER CHECK(age_limit IS NULL OR age_limit > 0),
    CHECK(left_root != right_root)
) STRICT;
INSERT INTO pair_next (id,revision,name,left_root,right_root,mode,modification_times,extended_attributes,permissions,durability,left_identity,right_identity,schedule,schedule_minutes,filters,size_limit,left_mount,right_mount,age_limit)
    SELECT id,revision,name,left_root,right_root,mode,modification_times,extended_attributes,permissions,durability,left_identity,right_identity,schedule,schedule_minutes,filters,size_limit,left_mount,right_mount,age_limit FROM pair;
DROP TABLE pair;
ALTER TABLE pair_next RENAME TO pair;
UPDATE state_meta SET minimum_reader=max(minimum_reader,18) WHERE singleton=1;
";

/// Folders this Mac shares, each with one paired device (ADR 0031);
/// forgetting the device ends its shares.
const SCHEMA_V17: &str = "
CREATE TABLE share (
    id BLOB PRIMARY KEY NOT NULL CHECK(length(id) = 16 AND id != zeroblob(16)),
    device BLOB NOT NULL REFERENCES device(id) ON DELETE CASCADE,
    root BLOB NOT NULL CHECK(length(root) > 0 AND substr(root,1,1) = x'2f' AND instr(root,x'00') = 0),
    name TEXT NOT NULL CHECK(length(trim(name)) > 0 AND instr(name, char(0)) = 0),
    created_ms INTEGER NOT NULL CHECK(created_ms >= 0)
) STRICT, WITHOUT ROWID;
CREATE INDEX share_device ON share(device);
";

// Per-pair canary path; older readers ignore the column.
const SCHEMA_V19: &str = "
ALTER TABLE pair ADD COLUMN canary BLOB CHECK(canary IS NULL OR length(canary) > 0);
";

// The person's automation choices (ADR 0036); no row means every
// setting's default. Older agents ignore the table.
const SCHEMA_V20: &str = "
CREATE TABLE automation_setting (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    low_power TEXT NOT NULL CHECK(low_power IN ('pause', 'run'))
) STRICT;
";

// Calendar schedules (ADR 0039): a time of day in minutes and a weekday
// bit set. Older readers cannot read 'daily', so the floor rises.
const SCHEMA_V21: &str = "
CREATE TABLE pair_next (
    id BLOB PRIMARY KEY NOT NULL CHECK(length(id) = 16 AND id != zeroblob(16)),
    revision INTEGER NOT NULL CHECK(revision > 0),
    name TEXT NOT NULL CHECK(length(trim(name)) > 0 AND instr(name, char(0)) = 0),
    left_root BLOB NOT NULL CHECK(length(left_root) > 0 AND instr(left_root,x'00') = 0 AND
        (substr(left_root,1,1) = x'2f' OR (length(left_root) > length('sftp://') AND substr(left_root,1,length('sftp://')) = CAST('sftp://' AS BLOB)) OR
         (length(left_root) > length('peer://') AND substr(left_root,1,length('peer://')) = CAST('peer://' AS BLOB)))),
    right_root BLOB NOT NULL CHECK(length(right_root) > 0 AND instr(right_root,x'00') = 0 AND
        (substr(right_root,1,1) = x'2f' OR (length(right_root) > length('sftp://') AND substr(right_root,1,length('sftp://')) = CAST('sftp://' AS BLOB)) OR
         (length(right_root) > length('peer://') AND substr(right_root,1,length('peer://')) = CAST('peer://' AS BLOB)))),
    mode TEXT NOT NULL CHECK(mode IN ('sync','mirror-left','mirror-right','backup-left','backup-right')),
    modification_times TEXT NOT NULL DEFAULT 'sync' CHECK(modification_times IN ('sync','ignore')),
    extended_attributes TEXT NOT NULL DEFAULT 'sync' CHECK(extended_attributes IN ('sync','ignore')),
    permissions TEXT NOT NULL DEFAULT 'ignore' CHECK(permissions IN ('sync','ignore')),
    durability TEXT NOT NULL DEFAULT 'standard' CHECK(durability IN ('standard','full')),
    left_identity BLOB CHECK(left_identity IS NULL OR length(left_identity) = 16),
    right_identity BLOB CHECK(right_identity IS NULL OR length(right_identity) = 16),
    schedule TEXT NOT NULL DEFAULT 'manual' CHECK(schedule IN ('manual','every','changes','daily')),
    schedule_minutes INTEGER CHECK(schedule_minutes IS NULL OR schedule_minutes BETWEEN 1 AND 10080),
    filters TEXT NOT NULL DEFAULT '' CHECK(instr(filters, char(0)) = 0),
    size_limit INTEGER CHECK(size_limit IS NULL OR size_limit > 0),
    left_mount TEXT CHECK(left_mount IS NULL OR length(left_mount) > 0),
    right_mount TEXT CHECK(right_mount IS NULL OR length(right_mount) > 0),
    age_limit INTEGER CHECK(age_limit IS NULL OR age_limit > 0),
    canary BLOB CHECK(canary IS NULL OR length(canary) > 0),
    schedule_time INTEGER CHECK(schedule_time IS NULL OR schedule_time BETWEEN 0 AND 1439),
    schedule_days INTEGER CHECK(schedule_days IS NULL OR schedule_days BETWEEN 1 AND 127),
    CHECK(left_root != right_root)
) STRICT;
INSERT INTO pair_next (id,revision,name,left_root,right_root,mode,modification_times,extended_attributes,permissions,durability,left_identity,right_identity,schedule,schedule_minutes,filters,size_limit,left_mount,right_mount,age_limit,canary)
    SELECT id,revision,name,left_root,right_root,mode,modification_times,extended_attributes,permissions,durability,left_identity,right_identity,schedule,schedule_minutes,filters,size_limit,left_mount,right_mount,age_limit,canary FROM pair;
DROP TABLE pair;
ALTER TABLE pair_next RENAME TO pair;
UPDATE state_meta SET minimum_reader=max(minimum_reader,21) WHERE singleton=1;
";
// The file event each pair side's folder had no unsynced change before,
// for replay when the agent starts (ADR 0002). Older readers ignore it.
const SCHEMA_V22: &str = "
CREATE TABLE watch_cursor (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    side TEXT NOT NULL CHECK(side IN ('left','right')),
    root BLOB NOT NULL CHECK(length(root) > 0 AND substr(root,1,1) = x'2f' AND instr(root,x'00') = 0),
    history TEXT NOT NULL CHECK(length(history) > 0),
    event INTEGER NOT NULL CHECK(event >= 0),
    PRIMARY KEY (pair_id, side)
) STRICT;
";

// Which folders hold a pair's records (ADR 0040). Older readers ignore
// the column and keep records in both folders, which a target that cannot
// hold them refuses, so the floor stays.
const SCHEMA_V23: &str = "
ALTER TABLE pair ADD COLUMN records TEXT NOT NULL DEFAULT 'both' CHECK(records IN ('both','source'));
";

// Moves (ADR 0042): a journal row can rename an entry back from `path` to
// `source`, and history counts moves. Older readers cannot undo a move, so
// the floor rises.
const SCHEMA_V24: &str = "
CREATE TABLE run_journal_next (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    run TEXT NOT NULL CHECK(length(run) > 0),
    seq INTEGER NOT NULL CHECK(seq >= 0),
    path BLOB NOT NULL CHECK(length(path) > 0 AND substr(path,1,1) != x'2f' AND instr(path,x'00') = 0),
    side TEXT NOT NULL CHECK(side IN ('left','right')),
    action TEXT NOT NULL CHECK(action IN ('create','replace','metadata','archive','move')),
    version BLOB NOT NULL,
    base_left BLOB,
    base_right BLOB,
    source BLOB CHECK(source IS NULL OR (length(source) > 0 AND substr(source,1,1) != x'2f' AND instr(source,x'00') = 0)),
    CHECK((base_left IS NULL) = (base_right IS NULL)),
    CHECK((action = 'move') = (source IS NOT NULL)),
    PRIMARY KEY (pair_id, run, seq)
) STRICT, WITHOUT ROWID;
INSERT INTO run_journal_next (pair_id,run,seq,path,side,action,version,base_left,base_right)
    SELECT pair_id,run,seq,path,side,action,version,base_left,base_right FROM run_journal;
DROP TABLE run_journal;
ALTER TABLE run_journal_next RENAME TO run_journal;
ALTER TABLE run_history ADD COLUMN moved INTEGER NOT NULL DEFAULT 0 CHECK(moved >= 0);
UPDATE state_meta SET minimum_reader=max(minimum_reader,24) WHERE singleton=1;
";

// The copy rate a pair's run shares across its copies (PLAN.md §4.9).
// Older readers ignore the column and copy at full speed, so the floor
// stays.
const SCHEMA_V25: &str = "
ALTER TABLE pair ADD COLUMN bandwidth_limit INTEGER CHECK(bandwidth_limit IS NULL OR bandwidth_limit >= 100000);
";
// Per-pair sync safety settings: review policy and removal protection.
// Older readers cannot enforce them, so the floor rises.
const SCHEMA_V26: &str = "
ALTER TABLE pair ADD COLUMN review_policy TEXT NOT NULL DEFAULT 'automatic' CHECK(review_policy IN ('automatic','required'));
ALTER TABLE pair ADD COLUMN removal_protection TEXT NOT NULL DEFAULT 'enabled' CHECK(removal_protection IN ('enabled','disabled'));
UPDATE state_meta SET minimum_reader=max(minimum_reader,26) WHERE singleton=1;
";

// Saved edits remain separate while a run commits under the active revision.
// Older agents cannot honor the pending settings, so they must refuse the state.
const SCHEMA_V27: &str = "
CREATE TABLE pending_pair (
    id BLOB PRIMARY KEY NOT NULL REFERENCES pair(id) ON DELETE CASCADE CHECK(length(id) = 16 AND id != zeroblob(16)),
    revision INTEGER NOT NULL CHECK(revision > 0),
    name TEXT NOT NULL CHECK(length(trim(name)) > 0 AND instr(name, char(0)) = 0),
    left_root BLOB NOT NULL CHECK(length(left_root) > 0 AND instr(left_root,x'00') = 0 AND
        (substr(left_root,1,1) = x'2f' OR (length(left_root) > length('sftp://') AND substr(left_root,1,length('sftp://')) = CAST('sftp://' AS BLOB)) OR
         (length(left_root) > length('peer://') AND substr(left_root,1,length('peer://')) = CAST('peer://' AS BLOB)))),
    right_root BLOB NOT NULL CHECK(length(right_root) > 0 AND instr(right_root,x'00') = 0 AND
        (substr(right_root,1,1) = x'2f' OR (length(right_root) > length('sftp://') AND substr(right_root,1,length('sftp://')) = CAST('sftp://' AS BLOB)) OR
         (length(right_root) > length('peer://') AND substr(right_root,1,length('peer://')) = CAST('peer://' AS BLOB)))),
    mode TEXT NOT NULL CHECK(mode IN ('sync','mirror-left','mirror-right','backup-left','backup-right')),
    modification_times TEXT NOT NULL DEFAULT 'sync' CHECK(modification_times IN ('sync','ignore')),
    extended_attributes TEXT NOT NULL DEFAULT 'sync' CHECK(extended_attributes IN ('sync','ignore')),
    permissions TEXT NOT NULL DEFAULT 'ignore' CHECK(permissions IN ('sync','ignore')),
    durability TEXT NOT NULL DEFAULT 'standard' CHECK(durability IN ('standard','full')),
    schedule TEXT NOT NULL DEFAULT 'manual' CHECK(schedule IN ('manual','every','changes','daily')),
    schedule_minutes INTEGER CHECK(schedule_minutes IS NULL OR schedule_minutes BETWEEN 1 AND 10080),
    filters TEXT NOT NULL DEFAULT '' CHECK(instr(filters, char(0)) = 0),
    size_limit INTEGER CHECK(size_limit IS NULL OR size_limit > 0),
    age_limit INTEGER CHECK(age_limit IS NULL OR age_limit > 0),
    canary BLOB CHECK(canary IS NULL OR length(canary) > 0),
    schedule_time INTEGER CHECK(schedule_time IS NULL OR schedule_time BETWEEN 0 AND 1439),
    schedule_days INTEGER CHECK(schedule_days IS NULL OR schedule_days BETWEEN 1 AND 127),
    records TEXT NOT NULL CHECK(records IN ('both','source')),
    bandwidth_limit INTEGER CHECK(bandwidth_limit IS NULL OR bandwidth_limit >= 100000),
    review_policy TEXT NOT NULL CHECK(review_policy IN ('automatic','required')),
    removal_protection TEXT NOT NULL CHECK(removal_protection IN ('enabled','disabled')),
    CHECK(left_root != right_root)
) STRICT;
UPDATE state_meta SET minimum_reader=max(minimum_reader,27) WHERE singleton=1;
";

// Removed pairs (ADR 0053): removal hides the pair at once, and the agent
// deletes its rows in short batches afterwards; deleting a million-file
// pair's rows in one statement held the writer for seconds. Older agents
// would show and sync a removed pair again, so the floor rises.
const SCHEMA_V28: &str = "
CREATE TABLE pair_removal (
    pair_id BLOB PRIMARY KEY NOT NULL REFERENCES pair(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
UPDATE state_meta SET minimum_reader=max(minimum_reader,28) WHERE singleton=1;
";

// Pairs whose automatic syncs wait until a person resumes them. Older
// agents ignore the table; V28 already keeps them out.
const SCHEMA_V29: &str = "
CREATE TABLE pair_pause (
    pair_id BLOB PRIMARY KEY NOT NULL REFERENCES pair(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
";

// How hard automatic syncs may work the Mac (ADR 0054). Older readers
// ignore the column and run at full effort, so the floor stays.
const SCHEMA_V30: &str = "
ALTER TABLE automation_setting ADD COLUMN automatic_effort TEXT NOT NULL DEFAULT 'gentle' CHECK(automatic_effort IN ('gentle','full'));
";

// The pair's writing run the agent admitted and has not seen end
// (ADR 0055): `running` while it works, `interrupted` once a start finds
// it still running, `ended` after it stopped without finishing, which
// keeps its journal for the run that continues it. Older agents ignore
// the table: they replace the journal as before and show no interrupted
// run, so the floor stays.
const SCHEMA_V31: &str = "
CREATE TABLE interrupted_run (
    pair_id BLOB PRIMARY KEY NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    started_ms INTEGER NOT NULL CHECK(started_ms >= 0),
    trigger TEXT NOT NULL CHECK(trigger IN ('manual','scheduled')),
    revision INTEGER NOT NULL CHECK(revision > 0),
    state TEXT NOT NULL CHECK(state IN ('running','interrupted','ended')),
    resume TEXT NOT NULL CHECK(resume IN ('auto','manual')),
    unclean INTEGER NOT NULL CHECK(unclean >= 0),
    wrote INTEGER NOT NULL CHECK(wrote IN (0,1)),
    keep_journal INTEGER NOT NULL CHECK(keep_journal IN (0,1)),
    chain_ms INTEGER NOT NULL CHECK(chain_ms >= 0)
) STRICT, WITHOUT ROWID;
";

// Changes a person chose to leave alone in the pair's next run, with the
// versions each side held, so the choice outlives an agent restart and a
// run continuing an interrupted one honors it (ADR 0055). Older agents
// ignore the table and forget the choice, as they always did, so the
// floor stays.
const SCHEMA_V32: &str = "
CREATE TABLE pending_skip (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    path BLOB NOT NULL CHECK(length(path) > 0 AND substr(path,1,1) != x'2f' AND instr(path,x'00') = 0),
    left_version BLOB,
    right_version BLOB,
    PRIMARY KEY (pair_id, path)
) STRICT, WITHOUT ROWID;
";

// Which remote folders may take an unchanged stat as an unchanged file
// (ADR 0057). Older agents ignore the column and read every remote file,
// which is safe, so the floor stays.
const SCHEMA_V33: &str = "
ALTER TABLE pair ADD COLUMN remote_stats TEXT NOT NULL DEFAULT 'targets' CHECK(remote_stats IN ('targets','everywhere'));
ALTER TABLE pending_pair ADD COLUMN remote_stats TEXT NOT NULL DEFAULT 'targets' CHECK(remote_stats IN ('targets','everywhere'));
";

// The identities of the folders each journaled run wrote, so Undo can
// confirm them for a first sync that stopped before it recorded any with
// the pair (ADR 0029). A row goes with its run's entries. A run an older
// agent journaled has none, and Undo checks it against the pair's
// identities, as before, so the floor stays.
const SCHEMA_V34: &str = "
CREATE TABLE journal_identity (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    run TEXT NOT NULL CHECK(length(run) > 0),
    left_identity BLOB NOT NULL CHECK(length(left_identity) = 16),
    right_identity BLOB NOT NULL CHECK(length(right_identity) = 16),
    PRIMARY KEY (pair_id, run)
) STRICT, WITHOUT ROWID;
";

// A pair whose state now lives in the target's immutable catalog. The
// epoch names the migration; generation 0's all-zero digest means the
// target has not acknowledged it, so local writers are still allowed.
// Older readers cannot route reads to the target, so the floor rises.
const SCHEMA_V35: &str = "
CREATE TABLE target_catalog (
    pair_id BLOB NOT NULL REFERENCES pair(id) ON DELETE CASCADE,
    epoch BLOB NOT NULL CHECK(length(epoch) = 16),
    generation INTEGER NOT NULL CHECK(generation >= 0),
    digest BLOB NOT NULL CHECK(length(digest) = 32),
    PRIMARY KEY (pair_id)
) STRICT, WITHOUT ROWID;
UPDATE state_meta SET minimum_reader=max(minimum_reader,35) WHERE singleton=1;
";

// Older journals kept no insertion order. Leave their ordinals NULL rather
// than inventing chronology from wall-clock timestamps or random run IDs.
const SCHEMA_V36: &str = "
ALTER TABLE journal_identity ADD COLUMN write_order INTEGER CHECK(write_order > 0);
CREATE UNIQUE INDEX journal_write_order ON journal_identity(pair_id, write_order);
UPDATE state_meta SET minimum_reader=max(minimum_reader,36) WHERE singleton=1;
";

// What each finished run left in the two folders' archives. A run an older
// agent recorded has NULL on both sides, which readers take as unknown.
// Older readers ignore the columns, so the floor stays.
const SCHEMA_V37: &str = "
ALTER TABLE run_history ADD COLUMN archived_left INTEGER CHECK(archived_left IS NULL OR archived_left >= 0);
ALTER TABLE run_history ADD COLUMN archived_right INTEGER CHECK(archived_right IS NULL OR archived_right >= 0);
";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("State I/O: {0}")]
    Io(#[from] io::Error),
    #[error("State database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("State directory or file has unsafe ownership, type or permissions")]
    UnsafeLocation,
    #[error("State database file was replaced or is a symlink")]
    ReplacedState,
    #[error("State storage must be on a supported local filesystem")]
    NonlocalStorage,
    #[error("Another agent owns the state writer lock: {0}")]
    WriterLocked(String),
    #[error("Refusing an unrecognized database; existing data was not migrated")]
    ForeignDatabase,
    #[error("State requires schema reader {found}; this build supports {supported}")]
    UnsupportedReader { found: i64, supported: i64 },
    #[error("Invalid state metadata: {0}")]
    InvalidState(&'static str),
    #[error("Pair does not exist")]
    PairNotFound,
    #[error("Pair configuration changed; refresh before updating it")]
    StaleRevision,
    #[error("Snapshot rows must be sorted by path with no duplicates")]
    UnsortedSnapshot,
}

/// Endpoint identity bytes, unknown until a pair's first sync.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct IdentityRow {
    pub left: Option<Vec<u8>>,
    pub right: Option<Vec<u8>>,
}

/// One stored conflict choice. Version bytes are opaque to this driver.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolutionRow {
    pub path: Vec<u8>,
    pub keep: String,
    pub left_version: Option<Vec<u8>>,
    pub right_version: Option<Vec<u8>>,
}

/// One side's stored observation of a path. Bytes are opaque to this driver.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotRow {
    pub path: Vec<u8>,
    pub fingerprint: Vec<u8>,
    pub version: Vec<u8>,
}

/// Opaque encoded snapshot fields. Borrowed callers can serialize a version
/// once without cloning each path and fingerprint at the database boundary.
pub trait SnapshotData {
    fn path(&self) -> &[u8];
    fn fingerprint(&self) -> &[u8];
    fn version(&self) -> &[u8];
}

impl SnapshotData for SnapshotRow {
    fn path(&self) -> &[u8] {
        &self.path
    }
    fn fingerprint(&self) -> &[u8] {
        &self.fingerprint
    }
    fn version(&self) -> &[u8] {
        &self.version
    }
}

impl<T: SnapshotData + ?Sized> SnapshotData for &T {
    fn path(&self) -> &[u8] {
        (**self).path()
    }
    fn fingerprint(&self) -> &[u8] {
        (**self).fingerprint()
    }
    fn version(&self) -> &[u8] {
        (**self).version()
    }
}

/// One stored base row. Version bytes are opaque to this driver.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BaseRow {
    pub path: Vec<u8>,
    pub left_version: Vec<u8>,
    pub right_version: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
pub enum BaseChange<'a> {
    Put {
        path: &'a [u8],
        left_version: &'a [u8],
        right_version: &'a [u8],
    },
    Remove {
        path: &'a [u8],
    },
}

#[derive(Clone, Debug)]
pub enum StateLocation {
    Default,
    Directory(PathBuf),
}

impl StateLocation {
    fn directory(&self) -> Result<PathBuf, Error> {
        if let Self::Directory(path) = self {
            if !path.is_absolute() {
                return Err(Error::InvalidState("State directory must be absolute"));
            }
            return Ok(path.clone());
        }
        #[cfg(target_os = "macos")]
        let path = home()?.join("Library/Application Support/Foldover");
        #[cfg(not(target_os = "macos"))]
        let path = match std::env::var_os("XDG_DATA_HOME") {
            Some(base) => PathBuf::from(base).join("foldover"),
            None => home()?.join(".local/share/foldover"),
        };
        if !path.is_absolute() {
            return Err(Error::InvalidState("State base directory must be absolute"));
        }
        Ok(path)
    }
}

fn home() -> Result<PathBuf, Error> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or(Error::InvalidState("HOME is unavailable"))
}

/// Storage records stay separate from validated domain configuration.
#[derive(Clone, Debug)]
pub struct PairValues {
    pub name: String,
    pub left_root: Vec<u8>,
    pub right_root: Vec<u8>,
    pub mode: String,
    pub modification_times: String,
    pub extended_attributes: String,
    pub permissions: String,
    pub durability: String,
    pub schedule: String,
    pub schedule_minutes: Option<i64>,
    pub filters: String,
    pub size_limit: Option<i64>,
    pub age_limit: Option<i64>,
    pub canary: Option<Vec<u8>>,
    pub schedule_time: Option<i64>,
    pub schedule_days: Option<i64>,
    pub records: String,
    pub bandwidth_limit: Option<i64>,
    pub review_policy: String,
    pub removal_protection: String,
    pub remote_stats: String,
}

#[derive(Clone, Debug)]
pub struct PairRow {
    pub id: Vec<u8>,
    pub revision: i64,
    pub values: PairValues,
}

pub struct Database {
    connection: Connection,
    _writer: Arc<File>,
    // The opened database's inode, held so a later read-only reopen can
    // prove it resolved to the same file.
    // Keep this after connection: closing another descriptor can release
    // this process's POSIX locks on the same inode.
    anchor: File,
    directory: PathBuf,
}

#[derive(Clone, Copy)]
enum FileShape {
    Empty,
    Existing,
}

impl Database {
    pub fn open(location: &StateLocation) -> Result<Self, Error> {
        let directory = location.directory()?;
        DirBuilder::new()
            .recursive(true)
            .mode(DIRECTORY_MODE)
            .create(&directory)?;
        let metadata = fs::symlink_metadata(&directory)?;
        if !metadata.is_dir()
            || metadata.uid() != current_user()
            || metadata.mode() & PERMISSION_BITS != DIRECTORY_MODE
        {
            return Err(Error::UnsafeLocation);
        }
        // SQLite NOFOLLOW also rejects system parent aliases such as macOS /var.
        let directory = fs::canonicalize(directory)?;
        let held = File::open(&directory)?;
        require_local(&held)?;
        exclude_from_backups(&held);
        let writer = Arc::new(private_file(&directory.join(WRITER_LOCK))?);
        lock_writer(&writer)?;
        let path = directory.join(DATABASE_NAME);
        let anchor = private_file(&path)?;
        let shape = if anchor.metadata()?.len() == 0 {
            FileShape::Empty
        } else {
            FileShape::Existing
        };

        // Compatibility checks precede writable SQLite opens and journal pragmas.
        let reader = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        let old_schema = inspect(&reader, shape)?;
        drop(reader);
        let mut connection = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        let schema = inspect(&connection, shape)?;
        if schema != old_schema {
            return Err(Error::InvalidState("Schema changed while opening state"));
        }
        migration_backup::cleanup(&directory, schema)?;
        if schema < SCHEMA_VERSION {
            if matches!(shape, FileShape::Existing) {
                backup(&connection, &directory, schema)?;
            }
            migrate(&mut connection, schema, &MIGRATIONS)?;
            migration_backup::cleanup(&directory, SCHEMA_VERSION)?;
        }
        connection.pragma_update(None, "foreign_keys", true)?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        let mode: String =
            connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(Error::InvalidState("SQLite refused WAL mode"));
        }
        Ok(Self {
            connection,
            _writer: writer,
            anchor,
            directory,
        })
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn create_pair(&mut self, values: &PairValues) -> Result<PairRow, Error> {
        let id = uuid::Uuid::new_v4().into_bytes();
        self.connection.execute(
            "INSERT INTO pair (id,revision,name,left_root,right_root,mode,modification_times,extended_attributes,permissions,durability,schedule,schedule_minutes,filters,size_limit,age_limit,canary,schedule_time,schedule_days,records,bandwidth_limit,review_policy,removal_protection,remote_stats) VALUES (?1,1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
            params![
                id.as_slice(),
                values.name,
                values.left_root,
                values.right_root,
                values.mode,
                values.modification_times,
                values.extended_attributes,
                values.permissions,
                values.durability,
                values.schedule,
                values.schedule_minutes,
                values.filters,
                values.size_limit,
                values.age_limit,
                values.canary,
                values.schedule_time,
                values.schedule_days,
                values.records,
                values.bandwidth_limit,
                values.review_policy,
                values.removal_protection,
                values.remote_stats
            ],
        )?;
        self.pair(&id)?
            .ok_or(Error::InvalidState("Inserted pair disappeared"))
    }

    pub fn pairs(&self) -> Result<Vec<PairRow>, Error> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT {PAIR_COLUMNS} FROM {} ORDER BY name COLLATE BINARY,id",
            pending::visible_pairs()
        ))?;
        let rows = statement.query_map([], pair_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn pairs_after(&self, after: Option<&[u8]>, limit: usize) -> Result<Vec<PairRow>, Error> {
        let limit = i64::try_from(limit)
            .ok()
            .filter(|limit| *limit > 0)
            .ok_or(Error::InvalidState("Pair page limit must be positive"))?;
        let mut statement = self.connection.prepare(&format!(
            "SELECT {PAIR_COLUMNS} FROM {} WHERE ?1 IS NULL OR id > ?1 ORDER BY id LIMIT ?2",
            pending::visible_pairs()
        ))?;
        let rows = statement.query_map(params![after, limit], pair_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn pair(&self, id: &[u8]) -> Result<Option<PairRow>, Error> {
        Ok(self
            .connection
            .query_row(
                &format!(
                    "SELECT {PAIR_COLUMNS} FROM {} WHERE id=?1",
                    pending::visible_pairs()
                ),
                [id],
                pair_row,
            )
            .optional()?)
    }

    pub fn update_pair(
        &mut self,
        id: &[u8],
        revision: i64,
        values: &PairValues,
    ) -> Result<PairRow, Error> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        pending::check_revision(&transaction, id, revision)?;
        let active_revision = pending::active_revision(&transaction, id)?;
        let next_revision = revision
            .checked_add(1)
            .ok_or(Error::InvalidState("Pair revision overflow"))?;
        let row = pending::apply_update(&transaction, id, active_revision, next_revision, values)?;
        transaction.commit()?;
        Ok(row)
    }

    /// The pair's recorded endpoint identities.
    pub fn identities(&self, pair: &[u8]) -> Result<IdentityRow, Error> {
        self.connection
            .query_row(
                "SELECT left_identity,right_identity FROM pair WHERE id=?1",
                [pair],
                |row| {
                    Ok(IdentityRow {
                        left: row.get(0)?,
                        right: row.get(1)?,
                    })
                },
            )
            .optional()?
            .ok_or(Error::PairNotFound)
    }

    /// Record identities, only while the pair keeps `revision`.
    pub fn record_identities(
        &mut self,
        pair: &[u8],
        revision: i64,
        left: &[u8],
        right: &[u8],
    ) -> Result<(), Error> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if transaction.execute(
            "UPDATE pair SET left_identity=?3,right_identity=?4 WHERE id=?1 AND revision=?2",
            params![pair, revision, left, right],
        )? == 0
        {
            return Err(revision_error(&transaction, pair)?);
        }
        transaction.commit()?;
        Ok(())
    }

    /// One side's stored observation, ordered by path.
    pub fn snapshot(&self, pair: &[u8], side: &str) -> Result<Vec<SnapshotRow>, Error> {
        let mut statement = self.connection.prepare(
            "SELECT path,fingerprint,version FROM snapshot_entry WHERE pair_id=?1 AND side=?2 ORDER BY path",
        )?;
        let rows = statement.query_map(params![pair, side], |row| {
            Ok(SnapshotRow {
                path: row.get(0)?,
                fingerprint: row.get(1)?,
                version: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Replace one side's observation, only while the pair keeps `revision`.
    pub fn replace_snapshot(
        &mut self,
        pair: &[u8],
        revision: i64,
        side: &str,
        rows: &[SnapshotRow],
    ) -> Result<(), Error> {
        self.replace_snapshot_data(pair, revision, side, rows)
    }

    /// Replace one side's observation from a slice in any order. The rows
    /// are sorted by raw path bytes before the streaming merge, so callers
    /// that already produce sorted rows can use [`Self::replace_snapshot_sorted`]
    /// and skip the sort.
    pub fn replace_snapshot_data<T: SnapshotData>(
        &mut self,
        pair: &[u8],
        revision: i64,
        side: &str,
        rows: &[T],
    ) -> Result<(), Error> {
        // SQLite sorts BLOB paths by memcmp, the same order Vec<u8>'s Ord
        // gives. Sort borrowed rows, then stream them into the merge.
        let mut given: Vec<&T> = rows.iter().collect();
        given.sort_by(|a, b| a.path().cmp(b.path()));
        self.replace_snapshot_sorted(pair, revision, side, given)
    }

    /// Replace one side's observation from rows already sorted by raw path
    /// bytes with no duplicates. Only bounded keyset pages of the stored side
    /// are materialized, and no whole-tree diff vectors are built, so a large
    /// side never adds a second full copy of the tree.
    ///
    /// Out-of-order or duplicate rows are rejected as input errors; the
    /// single transaction rolls back every write made before the bad row.
    pub fn replace_snapshot_sorted<I, T>(
        &mut self,
        pair: &[u8],
        revision: i64,
        side: &str,
        rows: I,
    ) -> Result<(), Error>
    where
        I: IntoIterator<Item = T>,
        T: SnapshotData,
    {
        let mut incoming = rows.into_iter();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<i64> = transaction
            .query_row("SELECT revision FROM pair WHERE id=?1", [pair], |row| {
                row.get(0)
            })
            .optional()?;
        match current {
            None => return Err(Error::PairNotFound),
            Some(current) if current != revision => return Err(Error::StaleRevision),
            Some(_) => {}
        }
        target_catalog::require_no_acknowledged_target(&transaction, pair)?;
        let mut remove = transaction
            .prepare("DELETE FROM snapshot_entry WHERE pair_id=?1 AND side=?2 AND path=?3")?;
        let mut insert = transaction.prepare(
            "INSERT INTO snapshot_entry (pair_id,side,path,fingerprint,version) VALUES (?1,?2,?3,?4,?5)",
        )?;
        let mut update = transaction.prepare(
            "UPDATE snapshot_entry SET fingerprint=?4,version=?5 WHERE pair_id=?1 AND side=?2 AND path=?3",
        )?;
        // The last pre-existing row fetched, used as the next keyset anchor.
        // It stays a stored row even if this page deletes or updates it, so
        // rows inserted from the incoming iterator are never re-read.
        let mut anchor: Option<Vec<u8>> = None;
        // The previous incoming path, to reject out-of-order and duplicate
        // input. The allocation is reused across rows.
        let mut last_incoming: Option<Vec<u8>> = None;
        // The next incoming row, taken before it is compared and written.
        let mut next: Option<T> = incoming.next();
        loop {
            // Read one bounded page into owned rows and close the statement
            // before any write touches the table.
            let page: Vec<SnapshotRow> = {
                let mut statement = transaction.prepare(
                    "SELECT path,fingerprint,version FROM snapshot_entry \
                     WHERE pair_id=?1 AND side=?2 AND path>?3 ORDER BY path LIMIT ?4",
                )?;
                let after: &[u8] = anchor.as_deref().unwrap_or(&[]);
                let rows = statement.query_map(
                    params![pair, side, after, SNAPSHOT_PAGE as i64],
                    |row| {
                        Ok(SnapshotRow {
                            path: row.get(0)?,
                            fingerprint: row.get(1)?,
                            version: row.get(2)?,
                        })
                    },
                )?;
                rows.collect::<Result<Vec<_>, _>>()?
            };
            if page.is_empty() {
                // The stored side is exhausted: every remaining incoming row
                // is an insert.
                while let Some(row) = next.take() {
                    push_sorted(&mut last_incoming, &row)?;
                    insert.execute(params![
                        pair,
                        side,
                        row.path(),
                        row.fingerprint(),
                        row.version()
                    ])?;
                    next = incoming.next();
                }
                break;
            }
            // Known before the page's writes, so the next read starts after
            // the last pre-existing path rather than after an inserted one.
            let next_anchor = page.last().expect("non-empty page").path.clone();
            for stored in &page {
                loop {
                    let Some(row) = next.as_ref() else {
                        remove.execute(params![pair, side, stored.path.as_slice()])?;
                        break;
                    };
                    match row.path().cmp(stored.path.as_slice()) {
                        Ordering::Less => {
                            let row = next.take().expect("checked above");
                            push_sorted(&mut last_incoming, &row)?;
                            insert.execute(params![
                                pair,
                                side,
                                row.path(),
                                row.fingerprint(),
                                row.version()
                            ])?;
                            next = incoming.next();
                        }
                        Ordering::Equal => {
                            let row = next.take().expect("checked above");
                            push_sorted(&mut last_incoming, &row)?;
                            if row.fingerprint() != stored.fingerprint.as_slice()
                                || row.version() != stored.version.as_slice()
                            {
                                update.execute(params![
                                    pair,
                                    side,
                                    row.path(),
                                    row.fingerprint(),
                                    row.version()
                                ])?;
                            }
                            next = incoming.next();
                            break;
                        }
                        Ordering::Greater => {
                            remove.execute(params![pair, side, stored.path.as_slice()])?;
                            break;
                        }
                    }
                }
            }
            if page.len() < SNAPSHOT_PAGE {
                // A short page ends the stored side; whatever remains is an
                // insert past the last stored path.
                while let Some(row) = next.take() {
                    push_sorted(&mut last_incoming, &row)?;
                    insert.execute(params![
                        pair,
                        side,
                        row.path(),
                        row.fingerprint(),
                        row.version()
                    ])?;
                    next = incoming.next();
                }
                break;
            }
            anchor = Some(next_anchor);
        }
        drop(remove);
        drop(insert);
        drop(update);
        transaction.commit()?;
        Ok(())
    }

    pub fn resolutions(&self, pair: &[u8]) -> Result<Vec<ResolutionRow>, Error> {
        let mut statement = self.connection.prepare(
            "SELECT path,keep,left_version,right_version FROM resolution WHERE pair_id=?1 ORDER BY path",
        )?;
        let rows = statement.query_map([pair], |row| {
            Ok(ResolutionRow {
                path: row.get(0)?,
                keep: row.get(1)?,
                left_version: row.get(2)?,
                right_version: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Store or replace a conflict choice, only while the pair keeps `revision`.
    pub fn record_resolution(
        &mut self,
        pair: &[u8],
        revision: i64,
        row: &ResolutionRow,
    ) -> Result<(), Error> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<i64> = transaction
            .query_row("SELECT revision FROM pair WHERE id=?1", [pair], |row| {
                row.get(0)
            })
            .optional()?;
        match current {
            None => return Err(Error::PairNotFound),
            Some(current) if current != revision => return Err(Error::StaleRevision),
            Some(_) => {}
        }
        transaction.execute(
            "INSERT INTO resolution (pair_id,path,keep,left_version,right_version) VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(pair_id,path) DO UPDATE SET keep=excluded.keep,left_version=excluded.left_version,right_version=excluded.right_version",
            params![pair, row.path, row.keep, row.left_version, row.right_version],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Every base row of a pair, ordered by raw path bytes.
    pub fn base_rows(&self, pair: &[u8]) -> Result<Vec<BaseRow>, Error> {
        let mut statement = self.connection.prepare(
            "SELECT path,left_version,right_version FROM base_entry WHERE pair_id=?1 ORDER BY path",
        )?;
        let rows = statement.query_map([pair], |row| {
            Ok(BaseRow {
                path: row.get(0)?,
                left_version: row.get(1)?,
                right_version: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Apply base changes atomically, only while the pair keeps `revision`.
    /// A stale revision means the plan was built for other roots or mode.
    pub fn change_base(
        &mut self,
        pair: &[u8],
        revision: i64,
        changes: &[BaseChange<'_>],
        journal: JournalChange<'_>,
    ) -> Result<(), Error> {
        self.change_base_observed::<SnapshotRow>(pair, revision, changes, journal, &[], &[])
    }

    /// `change_base`, also storing each side's entries as the writes behind
    /// the changes left them (ADR 0056), so the next run reuses their
    /// versions unread, and deleting the stored rows of `forgotten` paths,
    /// whose writes failed or reported nothing, so the next run reads them
    /// (ADR 0057). A snapshot row never outlives the base it proves. Both
    /// hold `(side, …)` pairs, `side` `left` or `right`.
    pub fn change_base_observed<T: SnapshotData>(
        &mut self,
        pair: &[u8],
        revision: i64,
        changes: &[BaseChange<'_>],
        journal: JournalChange<'_>,
        observed: &[(&str, T)],
        forgotten: &[(&str, &[u8])],
    ) -> Result<(), Error> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<i64> = transaction
            .query_row("SELECT revision FROM pair WHERE id=?1", [pair], |row| {
                row.get(0)
            })
            .optional()?;
        match current {
            None => return Err(Error::PairNotFound),
            Some(current) if current != revision => return Err(Error::StaleRevision),
            Some(_) => {}
        }
        target_catalog::require_no_acknowledged_target(&transaction, pair)?;
        {
            let mut put = transaction.prepare(
                "INSERT INTO base_entry (pair_id,path,left_version,right_version) VALUES (?1,?2,?3,?4)
                 ON CONFLICT(pair_id,path) DO UPDATE SET left_version=excluded.left_version,right_version=excluded.right_version",
            )?;
            let mut remove =
                transaction.prepare("DELETE FROM base_entry WHERE pair_id=?1 AND path=?2")?;
            // A synced path's conflict choice is spent. The table is
            // empty for nearly every pair, so one check per transaction
            // saves an indexed delete per base row against nothing.
            let has_resolutions: bool =
                transaction.query_row(HAS_RESOLUTIONS, [pair], |row| row.get(0))?;
            let mut resolved = has_resolutions
                .then(|| transaction.prepare("DELETE FROM resolution WHERE pair_id=?1 AND path=?2"))
                .transpose()?;
            for change in changes {
                match *change {
                    BaseChange::Put {
                        path,
                        left_version,
                        right_version,
                    } => {
                        put.execute(params![pair, path, left_version, right_version])?;
                        if let Some(resolved) = resolved.as_mut() {
                            resolved.execute(params![pair, path])?;
                        }
                    }
                    BaseChange::Remove { path } => {
                        remove.execute(params![pair, path])?;
                        if let Some(resolved) = resolved.as_mut() {
                            resolved.execute(params![pair, path])?;
                        }
                    }
                }
            }
        }
        if !forgotten.is_empty() {
            let mut forget = transaction
                .prepare("DELETE FROM snapshot_entry WHERE pair_id=?1 AND side=?2 AND path=?3")?;
            for (side, path) in forgotten {
                forget.execute(params![pair, side, path])?;
            }
        }
        if !observed.is_empty() {
            let mut store = transaction.prepare(
                "INSERT INTO snapshot_entry (pair_id,side,path,fingerprint,version) VALUES (?1,?2,?3,?4,?5)
                 ON CONFLICT(pair_id,side,path) DO UPDATE SET fingerprint=excluded.fingerprint,version=excluded.version",
            )?;
            for (side, row) in observed {
                store.execute(params![
                    pair,
                    side,
                    row.path(),
                    row.fingerprint(),
                    row.version()
                ])?;
            }
        }
        journal::apply(&transaction, pair, journal)?;
        transaction.commit()?;
        Ok(())
    }
}

/// Record an incoming row's path and reject a path that does not strictly
/// follow the previous one. The stored vector is reused across rows.
fn push_sorted<T: SnapshotData>(last: &mut Option<Vec<u8>>, row: &T) -> Result<(), Error> {
    if let Some(last) = last.as_ref()
        && row.path() <= last.as_slice()
    {
        return Err(Error::UnsortedSnapshot);
    }
    let stored = last.get_or_insert_with(Vec::new);
    stored.clear();
    stored.extend_from_slice(row.path());
    Ok(())
}

fn revision_error(connection: &Connection, id: &[u8]) -> Result<Error, Error> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pair WHERE id=?1)",
        [id],
        |row| row.get(0),
    )?;
    Ok(if exists {
        Error::StaleRevision
    } else {
        Error::PairNotFound
    })
}

fn current_user() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Take the writer lock, waiting briefly for a holder that is about to
/// let go; another agent holds it for good and is refused.
fn lock_writer(writer: &File) -> Result<(), Error> {
    let deadline = Instant::now() + WRITER_WAIT;
    loop {
        match writer.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(WRITER_RETRY);
            }
            Err(error) => return Err(Error::WriterLocked(error.to_string())),
        }
    }
}

fn private_file(path: &Path) -> Result<File, Error> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(FILE_MODE)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != current_user()
        || metadata.mode() & PERMISSION_BITS != FILE_MODE
    {
        return Err(Error::UnsafeLocation);
    }
    Ok(file)
}

/// Keep Time Machine away from the state (PLAN.md §4.7): a restored
/// base older than the folders could read their newer files as changes
/// and their removed ones as deletions to carry over. This is the sticky
/// exclusion `tmutil addexclusion` sets, so it moves with the folder.
/// Best effort: the state works either way, so a volume that refuses the
/// mark does not keep the agent from starting.
#[cfg(target_os = "macos")]
fn exclude_from_backups(directory: &File) {
    if rustix::fs::fgetxattr(directory, BACKUP_EXCLUSION, &mut [0_u8; 0][..]).is_ok() {
        return;
    }
    let _ = rustix::fs::fsetxattr(
        directory,
        BACKUP_EXCLUSION,
        EXCLUDED_BY_BACKUPD,
        rustix::fs::XattrFlags::empty(),
    );
}

#[cfg(not(target_os = "macos"))]
fn exclude_from_backups(_: &File) {}

fn require_local(file: &File) -> Result<(), Error> {
    let filesystem = rustix::fs::fstatfs(file).map_err(io::Error::from)?;
    #[cfg(target_os = "macos")]
    if filesystem.f_flags & libc::MNT_LOCAL as u32 == 0 {
        return Err(Error::NonlocalStorage);
    }
    #[cfg(target_os = "linux")]
    {
        use linux_raw_sys::general::{
            BTRFS_SUPER_MAGIC, EXT4_SUPER_MAGIC, OVERLAYFS_SUPER_MAGIC, TMPFS_MAGIC,
            XFS_SUPER_MAGIC,
        };
        // Unknown/network/FUSE storage is not a proven WAL location.
        if ![
            BTRFS_SUPER_MAGIC,
            EXT4_SUPER_MAGIC,
            OVERLAYFS_SUPER_MAGIC,
            TMPFS_MAGIC,
            XFS_SUPER_MAGIC,
        ]
        .contains(&(filesystem.f_type as u32))
        {
            return Err(Error::NonlocalStorage);
        }
    }
    Ok(())
}

fn inspect(connection: &Connection, shape: FileShape) -> Result<i64, Error> {
    let application: i64 =
        connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let schema: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if schema < 0 {
        return Err(Error::InvalidState("Negative schema version"));
    }
    if application != APPLICATION_ID {
        let objects: i64 = connection.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )?;
        if matches!(shape, FileShape::Existing) || application != 0 || schema != 0 || objects != 0 {
            return Err(Error::ForeignDatabase);
        }
    }
    if schema > SCHEMA_VERSION {
        return Err(Error::UnsupportedReader {
            found: schema,
            supported: SCHEMA_VERSION,
        });
    }
    if schema > 0 {
        if application != APPLICATION_ID {
            return Err(Error::ForeignDatabase);
        }
        let minimum: i64 = connection.query_row(
            "SELECT minimum_reader FROM state_meta WHERE singleton=1",
            [],
            |row| row.get(0),
        )?;
        if minimum <= 0 {
            return Err(Error::InvalidState("Invalid minimum reader"));
        }
        if minimum > SCHEMA_VERSION {
            return Err(Error::UnsupportedReader {
                found: minimum,
                supported: SCHEMA_VERSION,
            });
        }
    } else {
        let objects: i64 = connection.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )?;
        if objects != 0 {
            return Err(Error::ForeignDatabase);
        }
    }
    Ok(schema)
}

/// Run every step after `from` in one transaction, so a failure leaves the
/// database at its previous schema.
fn migrate(connection: &mut Connection, from: i64, steps: &[&str]) -> Result<(), Error> {
    let from = usize::try_from(from).map_err(|_| Error::InvalidState("Negative schema version"))?;
    // Rebuilding a parent must not cascade its children; open enables
    // enforcement after the transaction has verified every reference.
    connection.pragma_update(None, "foreign_keys", false)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for statements in steps.get(from..).unwrap_or_default() {
        transaction.execute_batch(statements)?;
    }
    let broken: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
        [],
        |row| row.get(0),
    )?;
    if broken {
        return Err(Error::InvalidState("Migration has invalid foreign keys"));
    }
    transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
    transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    transaction.commit()?;
    Ok(())
}

fn pair_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PairRow> {
    Ok(PairRow {
        id: row.get(0)?,
        revision: row.get(1)?,
        values: PairValues {
            name: row.get(2)?,
            left_root: row.get(3)?,
            right_root: row.get(4)?,
            mode: row.get(5)?,
            modification_times: row.get(6)?,
            extended_attributes: row.get(7)?,
            permissions: row.get(8)?,
            durability: row.get(9)?,
            schedule: row.get(10)?,
            schedule_minutes: row.get(11)?,
            filters: row.get(12)?,
            size_limit: row.get(13)?,
            age_limit: row.get(14)?,
            canary: row.get(15)?,
            schedule_time: row.get(16)?,
            schedule_days: row.get(17)?,
            records: row.get(18)?,
            bandwidth_limit: row.get(19)?,
            review_policy: row.get(20)?,
            removal_protection: row.get(21)?,
            remote_stats: row.get(22)?,
        },
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::cell::Cell;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::rc::Rc;

    /// The identities of the folders the tests' journaled runs wrote.
    pub(super) const FOLDERS: [&[u8]; 2] = [&[1; 16], &[2; 16]];

    pub(super) fn location() -> (tempfile::TempDir, StateLocation) {
        let directory = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(DIRECTORY_MODE))
            .tempdir()
            .unwrap();
        let location = StateLocation::Directory(directory.path().to_owned());
        (directory, location)
    }

    /// Remove a pair and purge its rows at once, as the agent does over
    /// several steps.
    pub(super) fn remove_and_purge(database: &mut Database, id: &[u8], revision: i64) {
        database.remove_pair(id, revision).unwrap();
        while database.purge_removed_pairs(100).unwrap() == Purge::Pending {}
    }

    pub(super) fn values() -> PairValues {
        PairValues {
            name: "pair".into(),
            left_root: b"/left".to_vec(),
            right_root: b"/right".to_vec(),
            mode: "sync".into(),
            modification_times: "sync".into(),
            extended_attributes: "sync".into(),
            permissions: "ignore".into(),
            durability: "standard".into(),
            schedule: "manual".into(),
            schedule_minutes: None,
            filters: String::new(),
            size_limit: None,
            age_limit: None,
            canary: None,
            schedule_time: None,
            schedule_days: None,
            records: "both".into(),
            bandwidth_limit: None,
            review_policy: "automatic".into(),
            removal_protection: "enabled".into(),
            remote_stats: "targets".into(),
        }
    }

    /// A child process this one starts holds a copy of the lock's
    /// descriptor until it runs its program; an open in that moment waits
    /// it out instead of reporting another agent.
    #[test]
    fn a_briefly_held_writer_lock_is_waited_for() {
        let (directory, location) = location();
        drop(Database::open(&location).unwrap());
        let held = File::open(directory.path().join(WRITER_LOCK)).unwrap();
        held.lock().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(held);
        });
        let opened = Database::open(&location);
        release.join().unwrap();
        assert!(opened.is_ok(), "{:?}", opened.err());
    }

    #[test]
    fn persists_pairs_in_wal_and_has_one_writer() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        assert!(matches!(
            Database::open(&location),
            Err(Error::WriterLocked(_))
        ));
        let saved = database.create_pair(&values()).unwrap();
        let mode: String = database
            .connection
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        drop(database);
        let database = Database::open(&location).unwrap();
        assert_eq!(database.pairs().unwrap().len(), 1);
        assert_eq!(
            database.pair(&saved.id).unwrap().unwrap().values.name,
            "pair"
        );
    }

    /// PLAN.md §4.7: Time Machine skips the state, by the same mark
    /// `tmutil addexclusion` leaves.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_state_directory_is_excluded_from_backups() {
        let (_directory, location) = location();
        let database = Database::open(&location).unwrap();
        let held = File::open(database.directory()).unwrap();
        let mut value = [0_u8; 128];
        let size = rustix::fs::fgetxattr(&held, BACKUP_EXCLUSION, &mut value).unwrap();
        assert_eq!(&value[..size], EXCLUDED_BY_BACKUPD);
        drop(database);
        // Opening again keeps it.
        Database::open(&location).unwrap();
        let size = rustix::fs::fgetxattr(&held, BACKUP_EXCLUSION, &mut value).unwrap();
        assert_eq!(&value[..size], EXCLUDED_BY_BACKUPD);
    }

    #[test]
    fn schema_constraints_and_revision_guard_preserve_existing_data() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let saved = database.create_pair(&values()).unwrap();
        let mut update = values();
        update.name = "'; DROP TABLE pair; --".into();
        let changed = database
            .update_pair(&saved.id, saved.revision, &update)
            .unwrap();
        assert_eq!(changed.revision, saved.revision + 1);
        assert!(matches!(
            database.update_pair(&saved.id, saved.revision, &values()),
            Err(Error::StaleRevision)
        ));
        assert_eq!(
            database.pair(&saved.id).unwrap().unwrap().values.name,
            update.name
        );
        update.left_root = b"relative".to_vec();
        assert!(database.create_pair(&update).is_err());
        update = values();
        update.mode = "unknown".into();
        assert!(database.create_pair(&update).is_err());
        assert_eq!(database.pairs().unwrap().len(), 1);
    }

    #[test]
    fn daily_schedule_columns_round_trip_within_their_bounds() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let mut input = values();
        input.schedule = "daily".into();
        input.schedule_time = Some(1080);
        input.schedule_days = Some(0x1f);
        let saved = database.create_pair(&input).unwrap();
        let stored = database.pair(&saved.id).unwrap().unwrap();
        assert_eq!(stored.values.schedule_time, Some(1080));
        assert_eq!(stored.values.schedule_days, Some(0x1f));
        for (time, days) in [
            (Some(1440), Some(0x1f)),
            (Some(0), Some(0)),
            (Some(0), Some(128)),
        ] {
            let mut bad = values();
            bad.schedule = "daily".into();
            bad.schedule_time = time;
            bad.schedule_days = days;
            assert!(database.create_pair(&bad).is_err());
        }
    }

    #[test]
    fn refuses_future_and_foreign_databases_without_changing_bytes() {
        for future in [true, false] {
            let (directory, location) = location();
            let path = directory.path().join(DATABASE_NAME);
            let file = private_file(&path).unwrap();
            drop(file);
            let connection = Connection::open(&path).unwrap();
            if future {
                connection
                    .pragma_update(None, "application_id", APPLICATION_ID)
                    .unwrap();
                connection
                    .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                    .unwrap();
            } else {
                connection
                    .execute_batch(
                        "CREATE TABLE unrelated(value TEXT); INSERT INTO unrelated VALUES('keep');",
                    )
                    .unwrap();
            }
            drop(connection);
            let before = fs::read(&path).unwrap();
            assert!(Database::open(&location).is_err());
            assert_eq!(fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn rejects_symlink_files_and_unsafe_directories() {
        let (directory, location) = location();
        let outside = tempfile::NamedTempFile::new().unwrap();
        symlink(outside.path(), directory.path().join(DATABASE_NAME)).unwrap();
        assert!(Database::open(&location).is_err());
        assert_eq!(outside.as_file().metadata().unwrap().len(), 0);
        fs::remove_file(directory.path().join(DATABASE_NAME)).unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(
            Database::open(&location),
            Err(Error::UnsafeLocation)
        ));
    }

    #[test]
    fn resolves_parent_aliases_but_rejects_a_symlinked_state_directory() {
        let (directory, _) = location();
        let alias = directory.path().join("parent-alias");
        symlink(directory.path(), &alias).unwrap();
        let state = alias.join("state");
        let location = StateLocation::Directory(state);
        let mut database = Database::open(&location).unwrap();
        let saved = database.create_pair(&values()).unwrap();
        drop(database);
        let database = Database::open(&location).unwrap();
        assert_eq!(database.pair(&saved.id).unwrap().unwrap().id, saved.id);
        drop(database);

        let state_alias = directory.path().join("state-alias");
        symlink(directory.path().join("state"), &state_alias).unwrap();
        assert!(matches!(
            Database::open(&StateLocation::Directory(state_alias)),
            Err(Error::UnsafeLocation)
        ));
    }

    #[test]
    fn refuses_an_unmarked_existing_sqlite_container_even_without_tables() {
        let (directory, location) = location();
        let path = directory.path().join(DATABASE_NAME);
        drop(private_file(&path).unwrap());
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch("VACUUM").unwrap();
        drop(connection);
        let before = fs::read(&path).unwrap();
        assert!(!before.is_empty());
        assert!(matches!(
            Database::open(&location),
            Err(Error::ForeignDatabase)
        ));
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn minimum_reader_refusal_preserves_current_schema_data() {
        let (directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        database.create_pair(&values()).unwrap();
        database
            .connection
            .execute(
                "UPDATE state_meta SET minimum_reader=?1",
                [SCHEMA_VERSION + 1],
            )
            .unwrap();
        drop(database);
        let path = directory.path().join(DATABASE_NAME);
        let before = fs::read(&path).unwrap();
        assert!(matches!(
            Database::open(&location),
            Err(Error::UnsupportedReader { .. })
        ));
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn retrying_a_migration_keeps_only_one_backup_of_that_schema() {
        let (directory, location) = location();
        let database = Database::open(&location).unwrap();
        backup(&database.connection, directory.path(), SCHEMA_VERSION).unwrap();
        backup(&database.connection, directory.path(), SCHEMA_VERSION).unwrap();
        let copies = fs::read_dir(directory.path())
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("state-before-")
            })
            .count();
        assert_eq!(
            copies, 1,
            "migration retries must not accumulate database copies"
        );
    }

    #[test]
    fn opening_state_cleans_backups_only_after_the_upgrade_commits() {
        let (directory, location) = location();
        let path = directory.path().join(DATABASE_NAME);
        drop(private_file(&path).unwrap());
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(SCHEMA_V1).unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        connection.pragma_update(None, "user_version", 1).unwrap();
        drop(connection);
        let old = directory
            .path()
            .join(format!("state-before-v1-{}.db", uuid::Uuid::new_v4()));
        fs::write(&old, b"abandoned backup").unwrap();
        let database = Database::open(&location).unwrap();
        assert!(!old.exists());
        let complete = directory.path().join("state-before-v1-completed.db");
        assert!(complete.exists());
        drop(database);
        // Simulate cleanup interrupted after migration committed. Reopening
        // must retry cleanup even though no new migration is needed.
        fs::write(&old, b"leftover").unwrap();
        drop(Database::open(&location).unwrap());
        assert!(!old.exists());
        assert!(complete.exists());
    }

    #[test]
    fn online_backup_includes_committed_wal_rows() {
        let (directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let saved = database.create_pair(&values()).unwrap();
        assert!(
            fs::metadata(directory.path().join("state.db-wal"))
                .unwrap()
                .len()
                > 0
        );
        backup(&database.connection, directory.path(), SCHEMA_VERSION).unwrap();
        let prefix = format!("state-before-v{SCHEMA_VERSION}-");
        let entry = fs::read_dir(directory.path())
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
            .unwrap();
        let copy =
            Connection::open_with_flags(entry.path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let name: String = copy
            .query_row("SELECT name FROM pair WHERE id=?1", [saved.id], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(name, saved.values.name);
    }

    #[test]
    fn initial_migration_backs_up_existing_container_and_rolls_back_bad_sql() {
        let (directory, location) = location();
        let path = directory.path().join(DATABASE_NAME);
        drop(private_file(&path).unwrap());
        let mut connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        assert!(
            migrate(
                &mut connection,
                0,
                &[SCHEMA_V1, "CREATE TABLE partial(value); INVALID SQL;"]
            )
            .is_err()
        );
        let partial: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name='partial'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(partial, 0);
        drop(connection);
        let database = Database::open(&location).unwrap();
        assert!(database.pairs().unwrap().is_empty());
        let backups = fs::read_dir(directory.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("state-before-v0-")
            })
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1);
        let original =
            Connection::open_with_flags(backups[0].path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        assert_eq!(
            original
                .pragma_query_value::<i64, _>(None, "user_version", |row| row.get(0))
                .unwrap(),
            0
        );
    }

    pub(super) fn put<'a>(path: &'a [u8], version: &'a [u8]) -> BaseChange<'a> {
        BaseChange::Put {
            path,
            left_version: version,
            right_version: version,
        }
    }

    #[test]
    fn base_changes_are_atomic_revision_bound_and_ordered() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        database
            .change_base(
                &pair.id,
                1,
                &[put(b"b", b"2"), put(b"a", b"1")],
                JournalChange::None,
            )
            .unwrap();
        let paths: Vec<_> = database
            .base_rows(&pair.id)
            .unwrap()
            .into_iter()
            .map(|row| row.path)
            .collect();
        assert_eq!(paths, [b"a".to_vec(), b"b".to_vec()]);

        database
            .change_base(
                &pair.id,
                1,
                &[put(b"a", b"3"), BaseChange::Remove { path: b"b" }],
                JournalChange::None,
            )
            .unwrap();
        assert_eq!(
            database.base_rows(&pair.id).unwrap(),
            [BaseRow {
                path: b"a".to_vec(),
                left_version: b"3".to_vec(),
                right_version: b"3".to_vec(),
            }]
        );

        // An invalid row rolls back the whole change.
        assert!(
            database
                .change_base(
                    &pair.id,
                    1,
                    &[put(b"c", b"4"), put(b"/absolute", b"5")],
                    JournalChange::None
                )
                .is_err()
        );
        assert_eq!(database.base_rows(&pair.id).unwrap().len(), 1);

        assert!(matches!(
            database.change_base(&pair.id, 2, &[put(b"c", b"4")], JournalChange::None),
            Err(Error::StaleRevision)
        ));
        assert!(matches!(
            database.change_base(&[7; 16], 1, &[put(b"c", b"4")], JournalChange::None),
            Err(Error::PairNotFound)
        ));
        assert_eq!(database.base_rows(&pair.id).unwrap().len(), 1);
    }

    #[test]
    fn observed_writes_update_the_snapshot_with_their_base() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let row = |path: &[u8], fingerprint: &[u8], version: &[u8]| SnapshotRow {
            path: path.to_vec(),
            fingerprint: fingerprint.to_vec(),
            version: version.to_vec(),
        };
        database
            .replace_snapshot(&pair.id, 1, "right", &[row(b"a", b"old", b"0")])
            .unwrap();

        database
            .change_base_observed(
                &pair.id,
                1,
                &[put(b"a", b"1"), put(b"b", b"2")],
                JournalChange::None,
                &[
                    ("right", row(b"a", b"fa", b"1")),
                    ("right", row(b"b", b"fb", b"2")),
                ],
                &[],
            )
            .unwrap();
        assert_eq!(
            database.snapshot(&pair.id, "right").unwrap(),
            [row(b"a", b"fa", b"1"), row(b"b", b"fb", b"2")]
        );
        assert!(database.snapshot(&pair.id, "left").unwrap().is_empty());

        // A failed write's path is read again next run.
        database
            .change_base_observed::<SnapshotRow>(
                &pair.id,
                1,
                &[],
                JournalChange::None,
                &[],
                &[("right", b"a"), ("left", b"b")],
            )
            .unwrap();
        assert_eq!(
            database.snapshot(&pair.id, "right").unwrap(),
            [row(b"b", b"fb", b"2")]
        );

        // A stale revision stores neither the base nor the observation.
        assert!(matches!(
            database.change_base_observed(
                &pair.id,
                2,
                &[put(b"c", b"3")],
                JournalChange::None,
                &[("right", row(b"c", b"fc", b"3"))],
                &[("right", b"b")],
            ),
            Err(Error::StaleRevision)
        ));
        assert_eq!(database.snapshot(&pair.id, "right").unwrap().len(), 1);
        assert_eq!(database.base_rows(&pair.id).unwrap().len(), 2);
    }

    #[test]
    fn root_changes_and_removal_discard_the_base_but_renames_keep_it() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        database
            .change_base(&pair.id, 1, &[put(b"a", b"1")], JournalChange::None)
            .unwrap();

        let mut renamed = values();
        renamed.name = "renamed".into();
        database.update_pair(&pair.id, 1, &renamed).unwrap();
        assert_eq!(database.base_rows(&pair.id).unwrap().len(), 1);

        // A stale update changes nothing, including the base.
        let mut moved = renamed.clone();
        moved.right_root = b"/elsewhere".to_vec();
        assert!(matches!(
            database.update_pair(&pair.id, 1, &moved),
            Err(Error::StaleRevision)
        ));
        assert_eq!(database.base_rows(&pair.id).unwrap().len(), 1);

        // A mode change invalidates the base too.
        let mut mirrored = renamed.clone();
        mirrored.mode = "mirror-left".into();
        database.update_pair(&pair.id, 2, &mirrored).unwrap();
        assert!(database.base_rows(&pair.id).unwrap().is_empty());

        database
            .change_base(&pair.id, 3, &[put(b"a", b"1")], JournalChange::None)
            .unwrap();
        database.update_pair(&pair.id, 3, &moved).unwrap();
        assert!(database.base_rows(&pair.id).unwrap().is_empty());

        database
            .change_base(&pair.id, 4, &[put(b"a", b"1")], JournalChange::None)
            .unwrap();
        remove_and_purge(&mut database, &pair.id, 4);
        let orphans: i64 = database
            .connection
            .query_row("SELECT count(*) FROM base_entry", [], |row| row.get(0))
            .unwrap();
        assert_eq!(orphans, 0);
    }

    #[test]
    fn version_one_state_migrates_with_a_backup_and_keeps_pairs() {
        let (directory, location) = location();
        let path = directory.path().join(DATABASE_NAME);
        drop(private_file(&path).unwrap());
        let mut connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        let transaction = connection.transaction().unwrap();
        transaction.execute_batch(SCHEMA_V1).unwrap();
        transaction.pragma_update(None, "user_version", 1).unwrap();
        transaction.commit().unwrap();
        connection
            .execute(
                "INSERT INTO pair (id,revision,name,left_root,right_root,mode) VALUES (?1,1,'old',x'2f6c',x'2f72','sync')",
                [[9_u8; 16].as_slice()],
            )
            .unwrap();
        drop(connection);

        let mut database = Database::open(&location).unwrap();
        assert_eq!(database.pairs().unwrap()[0].values.name, "old");
        database
            .change_base(&[9; 16], 1, &[put(b"a", b"1")], JournalChange::None)
            .unwrap();
        let backups = fs::read_dir(directory.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("state-before-v1-")
            })
            .count();
        assert_eq!(backups, 1);
    }

    fn stored_rows(connection: &Connection, table: &str) -> Vec<Vec<rusqlite::types::Value>> {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {table} ORDER BY 1,2"))
            .unwrap();
        let columns = statement.column_count();
        statement
            .query_map([], |row| {
                (0..columns).map(|column| row.get(column)).collect()
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn sftp_migration_preserves_legacy_rows_backup_and_foreign_keys() {
        const LOCAL_ROOT_SCHEMA: usize = 13;
        let (directory, location) = location();
        let path = directory.path().join(DATABASE_NAME);
        drop(private_file(&path).unwrap());
        let mut connection = Connection::open(&path).unwrap();
        let transaction = connection.transaction().unwrap();
        for statements in &MIGRATIONS[..LOCAL_ROOT_SCHEMA] {
            transaction.execute_batch(statements).unwrap();
        }
        transaction
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        transaction
            .pragma_update(None, "user_version", LOCAL_ROOT_SCHEMA as i64)
            .unwrap();
        transaction.commit().unwrap();
        connection
            .pragma_update(None, "foreign_keys", true)
            .unwrap();
        let writer = private_file(&directory.path().join(WRITER_LOCK)).unwrap();
        writer.try_lock().unwrap();
        let anchor = File::open(&path).unwrap();
        let mut legacy = Database {
            connection,
            _writer: Arc::new(writer),
            anchor,
            directory: directory.path().to_owned(),
        };
        let mut input = values();
        input.left_root = b"/left/\xff".to_vec();
        input.modification_times = "ignore".into();
        input.permissions = "sync".into();
        input.durability = "full".into();
        input.schedule = "every".into();
        input.schedule_minutes = Some(37);
        input.filters = "*.tmp\nprivate".into();
        input.size_limit = Some(9876);
        input.age_limit = Some(42);
        let id = uuid::Uuid::new_v4().into_bytes();
        // A legacy agent's row; today's create_pair writes newer columns.
        legacy
            .connection
            .execute(
                "INSERT INTO pair (id,revision,name,left_root,right_root,mode,modification_times,extended_attributes,permissions,durability,schedule,schedule_minutes,filters,size_limit,age_limit) VALUES (?1,1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
                params![
                    id.as_slice(),
                    input.name,
                    input.left_root,
                    input.right_root,
                    input.mode,
                    input.modification_times,
                    input.extended_attributes,
                    input.permissions,
                    input.durability,
                    input.schedule,
                    input.schedule_minutes,
                    input.filters,
                    input.size_limit,
                    input.age_limit
                ],
            )
            .unwrap();
        let pair = PairRow {
            id: id.to_vec(),
            revision: 1,
            values: input.clone(),
        };
        // A legacy agent's rename; today's update_pair expects newer tables.
        input.name = "Preserved".into();
        legacy
            .connection
            .execute(
                "UPDATE pair SET name=?2, revision=revision+1 WHERE id=?1",
                params![pair.id, input.name],
            )
            .unwrap();
        let pair = PairRow {
            revision: pair.revision + 1,
            values: input.clone(),
            ..pair
        };
        legacy
            .record_identities(&pair.id, pair.revision, &[1; 16], &[2; 16])
            .unwrap();
        legacy
            .record_mounts(
                &pair.id,
                pair.revision,
                &MountRow {
                    left: Some("smb://nas/left".into()),
                    right: Some("smb://nas/right".into()),
                },
            )
            .unwrap();
        legacy
            .change_base(
                &pair.id,
                pair.revision,
                &[put(b"kept", b"version")],
                JournalChange::None,
            )
            .unwrap();
        legacy
            .record_resolution(
                &pair.id,
                pair.revision,
                &ResolutionRow {
                    path: b"conflict".to_vec(),
                    keep: "left".into(),
                    left_version: Some(b"left".to_vec()),
                    right_version: Some(b"right".to_vec()),
                },
            )
            .unwrap();
        legacy
            .replace_snapshot(
                &pair.id,
                pair.revision,
                "left",
                &[SnapshotRow {
                    path: b"kept".to_vec(),
                    fingerprint: b"fingerprint".to_vec(),
                    version: b"version".to_vec(),
                }],
            )
            .unwrap();
        // The legacy schema has no move count, so the row goes in as such.
        legacy
            .connection
            .execute(
                "INSERT INTO run_history (pair_id,started_ms,finished_ms,trigger,outcome,copied,updated,archived,recovered,conflicts,failures,archive,message)
                 VALUES (?1,1,2,'manual','completed',3,4,5,6,7,8,'archive','Preserved history')",
                params![pair.id],
            )
            .unwrap();
        legacy
            .set_pause(Some(PauseRow {
                until_ms: Some(123),
            }))
            .unwrap();
        let before: Vec<_> = [
            "pair",
            "base_entry",
            "resolution",
            "snapshot_entry",
            "run_history",
            "automation_pause",
        ]
        .into_iter()
        .map(|table| (table, stored_rows(&legacy.connection, table)))
        .collect();
        let minimum_reader = |connection: &Connection| {
            connection
                .query_row(
                    "SELECT minimum_reader FROM state_meta WHERE singleton=1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
        };
        let legacy_reader = minimum_reader(&legacy.connection);

        // A failure after rebuilding the parent must restore every child too.
        let mut broken = MIGRATIONS.to_vec();
        broken.push("INVALID SQL;");
        assert!(migrate(&mut legacy.connection, LOCAL_ROOT_SCHEMA as i64, &broken).is_err());
        for (table, expected) in &before {
            assert_eq!(&stored_rows(&legacy.connection, table), expected, "{table}");
        }
        assert_eq!(
            legacy
                .connection
                .pragma_query_value::<i64, _>(None, "user_version", |row| row.get(0))
                .unwrap(),
            LOCAL_ROOT_SCHEMA as i64
        );
        assert_eq!(minimum_reader(&legacy.connection), legacy_reader);
        drop(legacy);

        // Older readers cannot route to a target or preserve Undo ordering.
        let mut database = Database::open(&location).unwrap();
        assert_eq!(minimum_reader(&database.connection), 36);
        assert_eq!(
            database
                .connection
                .pragma_query_value::<i64, _>(None, "user_version", |row| row.get(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        for (table, expected) in &before {
            let mut expected = expected.clone();
            if *table == "pair" {
                // V19's canary, V21's schedule columns and V25's
                // bandwidth limit read NULL on every migrated row,
                // V23's records their default, and V26's safety
                // settings their defaults.
                for row in &mut expected {
                    row.extend([
                        rusqlite::types::Value::Null,
                        rusqlite::types::Value::Null,
                        rusqlite::types::Value::Null,
                        rusqlite::types::Value::Text("both".into()),
                        rusqlite::types::Value::Null,
                        rusqlite::types::Value::Text("automatic".into()),
                        rusqlite::types::Value::Text("enabled".into()),
                        // v33: the default, trusting only record-keeping targets.
                        rusqlite::types::Value::Text("targets".into()),
                    ]);
                }
            }
            if *table == "run_history" {
                // V24's move count starts at zero; V37's archive counts are
                // unknown for a run an older agent recorded.
                for row in &mut expected {
                    row.extend([
                        rusqlite::types::Value::Integer(0),
                        rusqlite::types::Value::Null,
                        rusqlite::types::Value::Null,
                    ]);
                }
            }
            assert_eq!(
                &stored_rows(&database.connection, table),
                &expected,
                "{table}"
            );
        }
        assert_eq!(
            database
                .connection
                .pragma_query_value::<i64, _>(None, "foreign_keys", |row| row.get(0))
                .unwrap(),
            1
        );
        let violations: i64 = database
            .connection
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(violations, 0);
        let backup = fs::read_dir(directory.path())
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("state-before-v13-")
            })
            .unwrap();
        let backup =
            Connection::open_with_flags(backup.path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        for (table, expected) in &before {
            assert_eq!(&stored_rows(&backup, table), expected, "backup {table}");
        }
        assert_eq!(
            backup
                .pragma_query_value::<i64, _>(None, "user_version", |row| row.get(0))
                .unwrap(),
            LOCAL_ROOT_SCHEMA as i64
        );
        assert_eq!(minimum_reader(&backup), legacy_reader);

        input.left_root = b"sftp://nas/srv/photos/\xff".to_vec();
        input.canary = Some(b"docs/canary.txt".to_vec());
        let stored = database.create_pair(&input).unwrap();
        assert_eq!(stored.values.canary, input.canary);
        input.left_root = format!("peer://{}/{}", "ab".repeat(32), "cd".repeat(16)).into_bytes();
        database.create_pair(&input).unwrap();
        for invalid in [
            b"relative".as_slice(),
            b"ftp://nas/path",
            b"sftp://",
            b"sftp://nas/\0bad",
            b"peer://",
        ] {
            input.left_root = invalid.to_vec();
            assert!(database.create_pair(&input).is_err(), "{invalid:?}");
        }
        remove_and_purge(&mut database, &pair.id, pair.revision);
        for table in ["base_entry", "resolution", "snapshot_entry", "run_history"] {
            assert!(
                stored_rows(&database.connection, table).is_empty(),
                "{table}"
            );
        }
    }

    #[test]
    fn identities_are_revision_bound_and_forgotten_per_changed_root() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        assert_eq!(
            database.identities(&pair.id).unwrap(),
            IdentityRow::default()
        );
        assert!(matches!(
            database.record_identities(&pair.id, 2, &[1; 16], &[2; 16]),
            Err(Error::StaleRevision)
        ));
        assert!(
            database
                .record_identities(&pair.id, 1, &[1; 15], &[2; 16])
                .is_err()
        );
        database
            .record_identities(&pair.id, 1, &[1; 16], &[2; 16])
            .unwrap();

        let mut renamed = values();
        renamed.name = "renamed".into();
        database.update_pair(&pair.id, 1, &renamed).unwrap();
        assert_eq!(
            database.identities(&pair.id).unwrap(),
            IdentityRow {
                left: Some(vec![1; 16]),
                right: Some(vec![2; 16])
            }
        );
        let mut moved = renamed.clone();
        moved.right_root = b"/elsewhere".to_vec();
        database.update_pair(&pair.id, 2, &moved).unwrap();
        assert_eq!(
            database.identities(&pair.id).unwrap(),
            IdentityRow {
                left: Some(vec![1; 16]),
                right: None
            }
        );
        assert!(matches!(
            database.identities(&[9; 16]),
            Err(Error::PairNotFound)
        ));
    }

    #[test]
    fn identities_are_forgotten_when_records_move() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let mut backup = values();
        backup.mode = "backup-left".into();
        let pair = database.create_pair(&backup).unwrap();
        let recorded = |database: &mut Database, revision| {
            database
                .record_identities(&pair.id, revision, &[1; 16], &[2; 16])
                .unwrap();
        };
        let both = IdentityRow {
            left: Some(vec![1; 16]),
            right: Some(vec![2; 16]),
        };

        // Records leaving a folder, or coming back, forget both identities.
        recorded(&mut database, 1);
        let mut source_only = backup.clone();
        source_only.records = "source".into();
        database.update_pair(&pair.id, 1, &source_only).unwrap();
        assert_eq!(
            database.identities(&pair.id).unwrap(),
            IdentityRow::default()
        );

        // A rename keeps them; reversing the Backup does not.
        recorded(&mut database, 2);
        let mut renamed = source_only.clone();
        renamed.name = "renamed".into();
        database.update_pair(&pair.id, 2, &renamed).unwrap();
        assert_eq!(database.identities(&pair.id).unwrap(), both);
        let mut reversed = renamed.clone();
        reversed.mode = "backup-right".into();
        database.update_pair(&pair.id, 3, &reversed).unwrap();
        assert_eq!(
            database.identities(&pair.id).unwrap(),
            IdentityRow::default()
        );

        recorded(&mut database, 4);
        database.update_pair(&pair.id, 4, &backup).unwrap();
        assert_eq!(
            database.identities(&pair.id).unwrap(),
            IdentityRow::default()
        );
    }

    #[test]
    fn resolutions_are_revision_bound_and_spent_by_base_changes() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let row = |path: &[u8]| ResolutionRow {
            path: path.to_vec(),
            keep: "left".into(),
            left_version: Some(b"l".to_vec()),
            right_version: None,
        };
        assert!(matches!(
            database.record_resolution(&pair.id, 2, &row(b"a")),
            Err(Error::StaleRevision)
        ));
        database.record_resolution(&pair.id, 1, &row(b"a")).unwrap();
        database.record_resolution(&pair.id, 1, &row(b"b")).unwrap();
        assert_eq!(
            database.resolutions(&pair.id).unwrap(),
            [row(b"a"), row(b"b")]
        );

        database
            .change_base(&pair.id, 1, &[put(b"a", b"1")], JournalChange::None)
            .unwrap();
        assert_eq!(database.resolutions(&pair.id).unwrap(), [row(b"b")]);

        let mut moved = values();
        moved.left_root = b"/moved".to_vec();
        database.update_pair(&pair.id, 1, &moved).unwrap();
        assert!(database.resolutions(&pair.id).unwrap().is_empty());
    }

    /// The empty-resolution fast path must not skip real spending: a
    /// changed path's choice is deleted, other paths' and other pairs'
    /// choices survive, and once the table is empty later changes still
    /// work.
    #[test]
    fn resolutions_are_spent_only_for_the_changed_paths_of_their_pair() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let other = database.create_pair(&values()).unwrap();
        let row = |path: &[u8]| ResolutionRow {
            path: path.to_vec(),
            keep: "left".into(),
            left_version: Some(b"l".to_vec()),
            right_version: None,
        };
        database.record_resolution(&pair.id, 1, &row(b"a")).unwrap();
        database.record_resolution(&pair.id, 1, &row(b"b")).unwrap();
        database
            .record_resolution(&other.id, 1, &row(b"c"))
            .unwrap();

        database
            .change_base(&pair.id, 1, &[put(b"a", b"1")], JournalChange::None)
            .unwrap();
        assert_eq!(database.resolutions(&pair.id).unwrap(), [row(b"b")]);
        assert_eq!(database.resolutions(&other.id).unwrap(), [row(b"c")]);

        database
            .change_base(
                &pair.id,
                1,
                &[BaseChange::Remove { path: b"b" }],
                JournalChange::None,
            )
            .unwrap();
        assert!(database.resolutions(&pair.id).unwrap().is_empty());

        // The fast path: no resolutions left, so the per-row deletes are
        // skipped, and a change that would have spent one still works.
        database
            .change_base(&pair.id, 1, &[put(b"d", b"2")], JournalChange::None)
            .unwrap();
        let paths: Vec<_> = database
            .base_rows(&pair.id)
            .unwrap()
            .into_iter()
            .map(|row| row.path)
            .collect();
        assert_eq!(paths, [b"a".to_vec(), b"d".to_vec()]);
        assert!(database.resolutions(&pair.id).unwrap().is_empty());
        assert_eq!(database.resolutions(&other.id).unwrap(), [row(b"c")]);
    }

    /// The fast path's check seeks the resolution primary key once per
    /// transaction rather than scanning the table.
    #[test]
    fn the_resolution_fast_path_check_seeks_the_primary_key() {
        let (_directory, location) = location();
        let database = Database::open(&location).unwrap();
        let mut statement = database
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {HAS_RESOLUTIONS}"))
            .unwrap();
        let plan = statement
            .query_map([b"pair".as_slice()], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("; ");
        assert!(
            plan.contains("SEARCH resolution USING PRIMARY KEY (pair_id=?)"),
            "{HAS_RESOLUTIONS} planned as {plan}"
        );
    }

    /// The keyset page read seeks the snapshot primary key, so the merge
    /// never sorts or scans the whole side.
    #[test]
    fn snapshot_keyset_pages_seek_the_primary_key() {
        let (_directory, location) = location();
        let database = Database::open(&location).unwrap();
        let mut statement = database
            .connection
            .prepare(
                "EXPLAIN QUERY PLAN SELECT path,fingerprint,version FROM snapshot_entry \
                 WHERE pair_id=?1 AND side=?2 AND path>?3 ORDER BY path LIMIT ?4",
            )
            .unwrap();
        let plan = statement
            .query_map(
                params![b"pair".as_slice(), "left", b"".as_slice(), 256i64],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("; ");
        assert!(
            plan.contains("SEARCH snapshot_entry USING PRIMARY KEY"),
            "keyset page planned as {plan}"
        );
    }

    #[test]
    fn snapshots_replace_whole_sides_and_follow_the_base_rules() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let row = |path: &[u8]| SnapshotRow {
            path: path.to_vec(),
            fingerprint: b"f".to_vec(),
            version: b"v".to_vec(),
        };
        database
            .replace_snapshot(&pair.id, 1, "left", &[row(b"a"), row(b"b")])
            .unwrap();
        database
            .replace_snapshot(&pair.id, 1, "right", &[row(b"c")])
            .unwrap();
        database
            .replace_snapshot(&pair.id, 1, "left", &[row(b"b")])
            .unwrap();
        assert_eq!(database.snapshot(&pair.id, "left").unwrap(), [row(b"b")]);
        assert_eq!(database.snapshot(&pair.id, "right").unwrap(), [row(b"c")]);
        assert!(
            database
                .replace_snapshot(&pair.id, 1, "middle", &[row(b"d")])
                .is_err()
        );
        assert!(matches!(
            database.replace_snapshot(&pair.id, 2, "left", &[]),
            Err(Error::StaleRevision)
        ));

        let mut renamed = values();
        renamed.name = "renamed".into();
        database.update_pair(&pair.id, 1, &renamed).unwrap();
        assert_eq!(database.snapshot(&pair.id, "left").unwrap().len(), 1);
        let mut ignoring = renamed.clone();
        ignoring.modification_times = "ignore".into();
        database.update_pair(&pair.id, 2, &ignoring).unwrap();
        assert!(database.snapshot(&pair.id, "left").unwrap().is_empty());
        assert!(database.snapshot(&pair.id, "right").unwrap().is_empty());
    }

    pub(super) fn snapshot_row(path: &[u8]) -> SnapshotRow {
        SnapshotRow {
            path: path.to_vec(),
            fingerprint: b"f".to_vec(),
            version: b"v".to_vec(),
        }
    }

    #[test]
    fn restoring_an_identical_snapshot_writes_nothing() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let rows = [snapshot_row(b"a"), snapshot_row(b"b"), snapshot_row(b"c")];
        database
            .replace_snapshot(&pair.id, 1, "left", &rows)
            .unwrap();

        let written = database.connection.total_changes();
        database
            .replace_snapshot(&pair.id, 1, "left", &rows)
            .unwrap();
        assert_eq!(database.connection.total_changes(), written);
        assert_eq!(database.snapshot(&pair.id, "left").unwrap(), rows);
    }

    #[test]
    fn replacing_a_snapshot_writes_only_the_difference() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let stored: Vec<_> = (0..50)
            .map(|index| snapshot_row(format!("p-{index:02}").as_bytes()))
            .collect();
        database
            .replace_snapshot(&pair.id, 1, "left", &stored)
            .unwrap();

        let mut replacement = stored.clone();
        replacement[0].fingerprint = b"changed".to_vec();
        replacement.remove(1);
        replacement.push(snapshot_row(b"p-50"));
        let written = database.connection.total_changes();
        database
            .replace_snapshot(&pair.id, 1, "left", &replacement)
            .unwrap();

        // One update, one delete, one insert among the untouched 48.
        assert_eq!(database.connection.total_changes() - written, 3);
        assert_eq!(database.snapshot(&pair.id, "left").unwrap(), replacement);
    }

    #[test]
    fn replacing_a_snapshot_accepts_unsorted_input() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let unsorted = [
            snapshot_row(b"c"),
            snapshot_row(b"a"),
            snapshot_row(b"d"),
            snapshot_row(b"b"),
        ];
        database
            .replace_snapshot(&pair.id, 1, "left", &unsorted)
            .unwrap();
        let mut sorted = unsorted.to_vec();
        sorted.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(database.snapshot(&pair.id, "left").unwrap(), sorted);

        // Unsorted input also merges against rows stored earlier.
        let unsorted = [snapshot_row(b"d"), snapshot_row(b"b"), snapshot_row(b"e")];
        database
            .replace_snapshot(&pair.id, 1, "left", &unsorted)
            .unwrap();
        let mut sorted = unsorted.to_vec();
        sorted.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(database.snapshot(&pair.id, "left").unwrap(), sorted);
    }

    #[test]
    fn a_duplicate_snapshot_path_fails_and_keeps_the_stored_rows() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let stored = [snapshot_row(b"a"), snapshot_row(b"b")];
        database
            .replace_snapshot(&pair.id, 1, "left", &stored)
            .unwrap();

        assert!(
            database
                .replace_snapshot(
                    &pair.id,
                    1,
                    "left",
                    &[snapshot_row(b"c"), snapshot_row(b"c")],
                )
                .is_err()
        );
        // A path already stored is a duplicate too.
        assert!(
            database
                .replace_snapshot(
                    &pair.id,
                    1,
                    "left",
                    &[snapshot_row(b"a"), snapshot_row(b"a")],
                )
                .is_err()
        );
        assert_eq!(database.snapshot(&pair.id, "left").unwrap(), stored);
    }

    #[test]
    fn replacing_a_snapshot_leaves_the_other_side_and_other_pairs_alone() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let other = database.create_pair(&values()).unwrap();
        database
            .replace_snapshot(&pair.id, 1, "left", &[snapshot_row(b"gone")])
            .unwrap();
        database
            .replace_snapshot(&pair.id, 1, "right", &[snapshot_row(b"kept")])
            .unwrap();
        database
            .replace_snapshot(&other.id, 1, "left", &[snapshot_row(b"also-kept")])
            .unwrap();

        database
            .replace_snapshot(&pair.id, 1, "left", &[snapshot_row(b"new")])
            .unwrap();
        assert_eq!(
            database.snapshot(&pair.id, "right").unwrap(),
            [snapshot_row(b"kept")]
        );
        assert_eq!(
            database.snapshot(&other.id, "left").unwrap(),
            [snapshot_row(b"also-kept")]
        );
    }

    #[test]
    fn snapshot_paths_compare_as_raw_bytes_around_the_separator() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        // BLOB order is memcmp: '-' < '.' < '/' < '0'.
        database
            .replace_snapshot(
                &pair.id,
                1,
                "left",
                &[
                    snapshot_row(b"a/x"),
                    snapshot_row(b"a0"),
                    snapshot_row(b"a"),
                    snapshot_row(b"a.txt"),
                    snapshot_row(b"a-b"),
                ],
            )
            .unwrap();
        assert_eq!(
            database.snapshot(&pair.id, "left").unwrap(),
            [
                snapshot_row(b"a"),
                snapshot_row(b"a-b"),
                snapshot_row(b"a.txt"),
                snapshot_row(b"a/x"),
                snapshot_row(b"a0"),
            ]
        );

        // Merging against stored neighbors keeps the same order.
        database
            .replace_snapshot(
                &pair.id,
                1,
                "left",
                &[
                    snapshot_row(b"a0"),
                    snapshot_row(b"a-b/x"),
                    snapshot_row(b"a"),
                ],
            )
            .unwrap();
        assert_eq!(
            database.snapshot(&pair.id, "left").unwrap(),
            [
                snapshot_row(b"a"),
                snapshot_row(b"a-b/x"),
                snapshot_row(b"a0"),
            ]
        );
    }

    fn page_rows(count: usize) -> Vec<SnapshotRow> {
        (0..count)
            .map(|index| snapshot_row(format!("p-{index:04}").as_bytes()))
            .collect()
    }

    #[test]
    fn streaming_replacement_matches_the_slice_api_across_page_edges() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let sorted_pair = database.create_pair(&values()).unwrap();
        let slice_pair = database.create_pair(&values()).unwrap();
        let initial = page_rows(600);
        database
            .replace_snapshot_sorted(&sorted_pair.id, 1, "left", initial.clone())
            .unwrap();
        database
            .replace_snapshot(&slice_pair.id, 1, "left", &initial)
            .unwrap();

        // Remove rows at both page boundaries, change three rows, and add
        // paths before, between, and after pages.
        let mut replacement: Vec<SnapshotRow> = (0..600)
            .filter(|index| !matches!(*index, 0 | 255 | 256 | 599))
            .map(|index| {
                let mut row = snapshot_row(format!("p-{index:04}").as_bytes());
                if matches!(index, 100 | 300 | 500) {
                    row.fingerprint = b"changed".to_vec();
                }
                row
            })
            .collect();
        replacement.push(snapshot_row(b"p-0000a"));
        replacement.push(snapshot_row(b"p-0255a"));
        replacement.push(snapshot_row(b"p-0600"));
        replacement.sort_by(|a, b| a.path.cmp(&b.path));

        database
            .replace_snapshot_sorted(&sorted_pair.id, 1, "left", replacement.clone())
            .unwrap();
        let mut unsorted = replacement.clone();
        unsorted.swap(0, 5);
        unsorted.swap(100, 200);
        database
            .replace_snapshot(&slice_pair.id, 1, "left", &unsorted)
            .unwrap();

        assert_eq!(
            database.snapshot(&sorted_pair.id, "left").unwrap(),
            replacement
        );
        assert_eq!(
            database.snapshot(&slice_pair.id, "left").unwrap(),
            replacement
        );

        // Empty input removes every stored row.
        database
            .replace_snapshot_sorted(&sorted_pair.id, 1, "left", Vec::<SnapshotRow>::new())
            .unwrap();
        database
            .replace_snapshot(&slice_pair.id, 1, "left", &[])
            .unwrap();
        assert!(
            database
                .snapshot(&sorted_pair.id, "left")
                .unwrap()
                .is_empty()
        );
        assert!(
            database
                .snapshot(&slice_pair.id, "left")
                .unwrap()
                .is_empty()
        );

        // Adding to an empty side agrees too.
        let added = page_rows(300);
        database
            .replace_snapshot_sorted(&sorted_pair.id, 1, "left", added.clone())
            .unwrap();
        let mut unsorted_added = added.clone();
        unsorted_added.reverse();
        database
            .replace_snapshot(&slice_pair.id, 1, "left", &unsorted_added)
            .unwrap();
        assert_eq!(database.snapshot(&sorted_pair.id, "left").unwrap(), added);
        assert_eq!(database.snapshot(&slice_pair.id, "left").unwrap(), added);
    }

    #[test]
    fn streaming_replacement_handles_page_aligned_sides() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        for count in [255, 256, 257, 512] {
            database
                .replace_snapshot_sorted(&pair.id, 1, "left", Vec::<SnapshotRow>::new())
                .unwrap();
            let initial = page_rows(count);
            database
                .replace_snapshot_sorted(&pair.id, 1, "left", initial.clone())
                .unwrap();
            assert_eq!(database.snapshot(&pair.id, "left").unwrap(), initial);

            // Change the first and last rows and add one past the end.
            let mut replacement = initial.clone();
            replacement[0].fingerprint = b"first".to_vec();
            replacement[count - 1].version = b"last".to_vec();
            replacement.push(snapshot_row(format!("p-{count:04}").as_bytes()));
            replacement.sort_by(|a, b| a.path.cmp(&b.path));
            database
                .replace_snapshot_sorted(&pair.id, 1, "left", replacement.clone())
                .unwrap();
            assert_eq!(database.snapshot(&pair.id, "left").unwrap(), replacement);
        }
    }

    #[test]
    fn streaming_replacement_rejects_unsorted_and_duplicate_input_with_rollback() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let stored = page_rows(300);
        database
            .replace_snapshot_sorted(&pair.id, 1, "left", stored.clone())
            .unwrap();

        // Out of order in the middle.
        let mut rows = stored.clone();
        rows.swap(10, 20);
        assert!(matches!(
            database.replace_snapshot_sorted(&pair.id, 1, "left", rows),
            Err(Error::UnsortedSnapshot)
        ));
        // Duplicate in the middle.
        let mut rows = stored.clone();
        rows[100] = rows[99].clone();
        assert!(matches!(
            database.replace_snapshot_sorted(&pair.id, 1, "left", rows),
            Err(Error::UnsortedSnapshot)
        ));
        // A duplicate of the last row, after the whole page is consumed.
        let mut rows = stored.clone();
        let last = rows.last().unwrap().clone();
        rows.push(last);
        assert!(matches!(
            database.replace_snapshot_sorted(&pair.id, 1, "left", rows),
            Err(Error::UnsortedSnapshot)
        ));
        // A duplicate of a path already stored, adjacent after sorting.
        let mut rows = stored.clone();
        let first = rows[0].clone();
        rows.push(first);
        rows.sort_by(|a, b| a.path.cmp(&b.path));
        assert!(matches!(
            database.replace_snapshot_sorted(&pair.id, 1, "left", rows),
            Err(Error::UnsortedSnapshot)
        ));
        // A descending pair at the very end.
        let mut rows = stored.clone();
        let last = rows.len() - 1;
        rows.swap(last - 1, last);
        assert!(matches!(
            database.replace_snapshot_sorted(&pair.id, 1, "left", rows),
            Err(Error::UnsortedSnapshot)
        ));
        // None of the rejected replacements changed the stored side.
        assert_eq!(database.snapshot(&pair.id, "left").unwrap(), stored);

        // A stale revision is rejected before any write, empty or not.
        assert!(matches!(
            database.replace_snapshot_sorted(&pair.id, 2, "left", Vec::<SnapshotRow>::new()),
            Err(Error::StaleRevision)
        ));
        assert!(matches!(
            database.replace_snapshot_sorted(&pair.id, 2, "left", stored.clone()),
            Err(Error::StaleRevision)
        ));
        assert!(matches!(
            database.replace_snapshot_sorted(b"missing-pair", 1, "left", stored.clone()),
            Err(Error::PairNotFound)
        ));
        assert_eq!(database.snapshot(&pair.id, "left").unwrap(), stored);
    }

    #[test]
    fn streaming_replacement_writes_only_the_difference() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let stored = page_rows(600);
        database
            .replace_snapshot_sorted(&pair.id, 1, "left", stored.clone())
            .unwrap();

        let written = database.connection.total_changes();
        database
            .replace_snapshot_sorted(&pair.id, 1, "left", stored.clone())
            .unwrap();
        assert_eq!(database.connection.total_changes(), written);

        let mut replacement = stored.clone();
        replacement[0].fingerprint = b"changed".to_vec();
        replacement.remove(1);
        replacement.push(snapshot_row(b"p-0600"));
        let written = database.connection.total_changes();
        database
            .replace_snapshot_sorted(&pair.id, 1, "left", replacement.clone())
            .unwrap();
        // One update, one delete, one insert among the untouched 598.
        assert_eq!(database.connection.total_changes() - written, 3);
        assert_eq!(database.snapshot(&pair.id, "left").unwrap(), replacement);
    }

    #[test]
    fn streaming_replacement_consumes_a_lazy_prefix() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        let rows = page_rows(600);

        // Only the taken prefix reaches the table.
        database
            .replace_snapshot_sorted(&pair.id, 1, "left", rows.iter().take(3).cloned())
            .unwrap();
        assert_eq!(
            database.snapshot(&pair.id, "left").unwrap(),
            rows[..3].to_vec()
        );

        // A lazy producer, never collected, reaches the table whole.
        database
            .replace_snapshot_sorted(&pair.id, 1, "left", Vec::<SnapshotRow>::new())
            .unwrap();
        let produced = Rc::new(Cell::new(0));
        let counter = Rc::clone(&produced);
        let rows = std::iter::from_fn(move || {
            let index = counter.get();
            if index < 600 {
                counter.set(index + 1);
                Some(snapshot_row(format!("p-{index:04}").as_bytes()))
            } else {
                None
            }
        });
        database
            .replace_snapshot_sorted(&pair.id, 1, "left", rows)
            .unwrap();
        assert_eq!(produced.get(), 600);
        assert_eq!(database.snapshot(&pair.id, "left").unwrap(), page_rows(600));
    }

    #[test]
    fn v25_to_v26_migration_preserves_existing_data_and_adds_safety_columns() {
        let (directory, location) = location();
        let path = directory.path().join(DATABASE_NAME);
        drop(private_file(&path).unwrap());
        let connection = Connection::open(&path).unwrap();
        for statements in &MIGRATIONS[..25] {
            connection.execute_batch(statements).unwrap();
        }
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        connection.pragma_update(None, "user_version", 25).unwrap();
        connection
            .pragma_update(None, "foreign_keys", true)
            .unwrap();
        let writer = private_file(&directory.path().join(WRITER_LOCK)).unwrap();
        writer.try_lock().unwrap();
        let anchor = File::open(&path).unwrap();
        let mut legacy = Database {
            connection,
            _writer: Arc::new(writer),
            anchor,
            directory: directory.path().to_owned(),
        };
        let id = [7; 16];
        // Insert with the shipping schema's columns; current create_pair
        // intentionally requires the two new columns.
        legacy.connection.execute(
            "INSERT INTO pair (id,revision,name,left_root,right_root,mode,modification_times,extended_attributes,permissions,durability,schedule,schedule_minutes,filters,size_limit) VALUES (?1,2,'Home backup',?2,?3,'backup-left','sync','sync','sync','standard','every',60,'GitHub/',1000000000)",
            params![id.as_slice(), b"/home/user".as_slice(), b"/target/backup".as_slice()],
        ).unwrap();
        legacy
            .record_identities(&id, 2, &[1; 16], &[2; 16])
            .unwrap();
        legacy
            .change_base(&id, 2, &[put(b"kept", b"version")], JournalChange::None)
            .unwrap();
        // The shipping schema's journal row; today's recording also reads
        // tables this schema lacks.
        legacy
            .connection
            .execute(
                "INSERT INTO run_journal (pair_id,run,seq,path,side,action,version) VALUES (?1,'writing-run',1,?2,'right','create',?3)",
                params![id.as_slice(), b"kept".as_slice(), b"version".as_slice()],
            )
            .unwrap();
        legacy.set_pause(Some(PauseRow { until_ms: None })).unwrap();
        let before: Vec<_> = ["pair", "base_entry", "run_journal", "automation_pause"]
            .into_iter()
            .map(|table| (table, stored_rows(&legacy.connection, table)))
            .collect();
        drop(legacy);

        let database = Database::open(&location).unwrap();
        for (table, mut expected) in before {
            if table == "pair" {
                for row in &mut expected {
                    row.extend([
                        rusqlite::types::Value::Text("automatic".into()),
                        rusqlite::types::Value::Text("enabled".into()),
                        // v33: the default, trusting only record-keeping targets.
                        rusqlite::types::Value::Text("targets".into()),
                    ]);
                }
            }
            assert_eq!(
                stored_rows(&database.connection, table),
                expected,
                "{table}"
            );
        }
        let schema: i64 = database
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        let minimum: i64 = database
            .connection
            .query_row(
                "SELECT minimum_reader FROM state_meta WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((schema, minimum), (SCHEMA_VERSION, 36));
        assert!(minimum > 25, "a shipping reader must refuse these policies");
        assert_eq!(database.pair(&id).unwrap().unwrap().revision, 2);
    }

    #[test]
    fn migration35_adds_the_target_catalog_and_raises_the_reader_floor() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        database
            .change_base(&pair.id, 1, &[put(b"kept", b"v")], JournalChange::None)
            .unwrap();
        // Drop V35's table and floor, and V36's and V37's columns,
        // recreating a V34 state.
        database
            .connection
            .execute_batch(
                "DROP INDEX journal_write_order; ALTER TABLE journal_identity DROP COLUMN write_order; DROP TABLE target_catalog; ALTER TABLE run_history DROP COLUMN archived_left; ALTER TABLE run_history DROP COLUMN archived_right; UPDATE state_meta SET minimum_reader=28; \
                 PRAGMA user_version=34;",
            )
            .unwrap();
        drop(database);

        let database = Database::open(&location).unwrap();
        assert_eq!(
            database
                .connection
                .pragma_query_value::<i64, _>(None, "user_version", |row| row.get(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        let minimum: i64 = database
            .connection
            .query_row(
                "SELECT minimum_reader FROM state_meta WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(minimum, 36);
        assert_eq!(
            database.pair(&pair.id).unwrap().unwrap().values.name,
            "pair"
        );
        assert_eq!(database.base_rows(&pair.id).unwrap().len(), 1);
        assert_eq!(database.target_catalog(&pair.id).unwrap(), None);
        let columns: Vec<String> = {
            let mut statement = database
                .connection
                .prepare("SELECT name FROM pragma_table_info('target_catalog') ORDER BY cid")
                .unwrap();
            statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(columns, ["pair_id", "epoch", "generation", "digest"]);
    }

    #[test]
    fn old_readers_are_refused_at_the_new_floor() {
        let (_directory, location) = location();
        let database = Database::open(&location).unwrap();
        let floor: i64 = database
            .connection
            .query_row(
                "SELECT minimum_reader FROM state_meta WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(floor, 36);
        // A floor above the schema this reader knows refuses it.
        let future = SCHEMA_VERSION + 1;
        database
            .connection
            .execute("UPDATE state_meta SET minimum_reader=?1", [future])
            .unwrap();
        drop(database);
        assert!(matches!(
            Database::open(&location),
            Err(Error::UnsupportedReader { found, supported })
                if found == future && supported == SCHEMA_VERSION
        ));
    }
}
