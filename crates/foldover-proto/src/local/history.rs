//! Finished runs per pair, newest first.

use serde::{Deserialize, Serialize};

use super::SideCounts;

pub const HISTORY_LIST: &str = "history.list";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HistoryTrigger {
    Manual,
    Scheduled,
    /// An undo of the sync before it: `archived` counts what that sync
    /// created, `recovered` what came back, `failures` what was left.
    Undo,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HistoryOutcome {
    Completed,
    Cancelled,
    /// Stopped before writing: too many deletions to make without asking.
    NeedsApproval,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRecord {
    /// Milliseconds since the Unix epoch.
    pub started_ms: u64,
    pub finished_ms: u64,
    pub trigger: HistoryTrigger,
    pub outcome: HistoryOutcome,
    pub copied: u64,
    /// Files and links renamed for moves the other folder made.
    #[serde(default)]
    pub moved: u64,
    pub updated: u64,
    pub archived: u64,
    pub recovered: u64,
    /// Entries the run left in each folder's archive; `None` for a run an
    /// older agent recorded.
    #[serde(default)]
    pub archived_in: Option<SideCounts>,
    pub conflicts: u64,
    pub failures: u64,
    /// The run's folder under `.foldover/archive`, when it archived anything.
    pub archive: Option<String>,
    pub message: Option<String>,
}

/// Up to `HISTORY_LIMIT` runs, newest first.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    pub runs: Vec<HistoryRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An agent that predates the counts omits them, so a client knows
    /// they were not recorded rather than that the archives were empty.
    #[test]
    fn history_without_archive_counts_reads_them_as_unrecorded() {
        let record = serde_json::json!({
            "started_ms": 1,
            "finished_ms": 2,
            "trigger": "manual",
            "outcome": "completed",
            "copied": 3,
            "moved": 0,
            "updated": 0,
            "archived": 1,
            "recovered": 0,
            "conflicts": 0,
            "failures": 0,
            "archive": "run",
            "message": null,
        });
        let parse = |value: serde_json::Value| {
            serde_json::from_value::<HistoryRecord>(value)
                .unwrap()
                .archived_in
        };
        assert_eq!(parse(record.clone()), None);
        let mut null = record.clone();
        null["archived_in"] = serde_json::Value::Null;
        assert_eq!(parse(null), None);
        let mut counted = record;
        counted["archived_in"] = serde_json::json!({"left": 0, "right": 2});
        assert_eq!(parse(counted), Some(SideCounts { left: 0, right: 2 }));
    }
}
