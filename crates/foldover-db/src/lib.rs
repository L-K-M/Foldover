//! `foldover-db` — driver layer. SQLite state storage: schema,
//! migrations and backups. Calls the OS directly; depends on no other
//! Foldover crate. See PLAN.md §4.4.

#[cfg(unix)]
mod database;

#[cfg(unix)]
pub use database::{
    AgentStart, AutomationSettingRow, BaseBlob, BaseChange, BaseRow, Database, DeviceRow, Error,
    HistoryRow, IdentityRow, InterruptedRow, JournalChange, JournalRow, JournalRun, MountRow,
    PairRow, PairValues, PauseRow, PreviousStop, Purge, ReadView, ReadViewError, ResolutionRow,
    RunEnd, RunMarker, ShareRow, SkipRow, SnapshotBlob, SnapshotData, SnapshotRow, StateLocation,
    TargetCatalogRow, TargetJournalEffect, WatchCursorRow,
};
