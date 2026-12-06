//! `foldover-state` — domain services layer. The typed store: pairs,
//! base, snapshots, journal, runs, conflicts and devices. Depends on
//! foldover-db. See PLAN.md §4.4.

mod base;
mod pairs;
pub mod target_store;

pub use base::BaseUpdate;
pub use foldover_db::{AgentStart, PreviousStop, StateLocation, TargetJournalEffect};
pub use pairs::{
    Device, Error, HISTORY_LIMIT, HistoryEntry, HistoryOutcome, InterruptedRun, Journal,
    JournalAction, JournalEntry, JournalUpdate, LowPowerSyncs, MountSources, PairStore, Pause,
    Purge, RecordedIdentities, Resume, RunEnd, RunJournal, RunMarker, RunRecordInputs, RunRecords,
    RunTrigger, Share, SnapshotEntry, WatchCursor, WritingRun,
};
