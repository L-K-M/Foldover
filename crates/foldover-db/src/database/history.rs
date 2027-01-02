//! Finished runs per pair, newest kept. Rows outlive configuration edits
//! and go with the pair.

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::{Database, Error};

/// One finished run. Strings are the schema's enumerations; counts are
/// non-negative.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryRow {
    pub started_ms: i64,
    pub finished_ms: i64,
    pub trigger: String,
    pub outcome: String,
    pub copied: i64,
    pub moved: i64,
    pub updated: i64,
    pub archived: i64,
    pub recovered: i64,
    pub conflicts: i64,
    pub failures: i64,
    pub archive: Option<String>,
    pub message: Option<String>,
    /// Entries left in each folder's archive; NULL for a run an older
    /// agent recorded, and NULL together.
    pub archived_left: Option<i64>,
    pub archived_right: Option<i64>,
}

impl Database {
    /// Store a finished run and drop the pair's rows beyond the newest `keep`.
    pub fn record_history(
        &mut self,
        pair: &[u8],
        row: &HistoryRow,
        keep: usize,
    ) -> Result<(), Error> {
        let keep = i64::try_from(keep).map_err(|_| Error::InvalidState("history limit"))?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists = transaction
            .query_row("SELECT 1 FROM pair WHERE id=?1", [pair], |_| Ok(()))
            .optional()?;
        if exists.is_none() {
            return Err(Error::PairNotFound);
        }
        transaction.execute(
            "INSERT OR REPLACE INTO run_history (pair_id,started_ms,finished_ms,trigger,outcome,copied,updated,archived,recovered,conflicts,failures,archive,message,moved,archived_left,archived_right)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
                pair,
                row.started_ms,
                row.finished_ms,
                row.trigger,
                row.outcome,
                row.copied,
                row.updated,
                row.archived,
                row.recovered,
                row.conflicts,
                row.failures,
                row.archive,
                row.message,
                row.moved,
                row.archived_left,
                row.archived_right
            ],
        )?;
        transaction.execute(
            "DELETE FROM run_history WHERE pair_id=?1 AND started_ms NOT IN
             (SELECT started_ms FROM run_history WHERE pair_id=?1 ORDER BY started_ms DESC LIMIT ?2)",
            params![pair, keep],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// The pair's newest runs first, at most `limit`.
    pub fn history(&self, pair: &[u8], limit: usize) -> Result<Vec<HistoryRow>, Error> {
        let limit = i64::try_from(limit).map_err(|_| Error::InvalidState("history limit"))?;
        let mut statement = self.connection.prepare(
            "SELECT started_ms,finished_ms,trigger,outcome,copied,updated,archived,recovered,conflicts,failures,archive,message,moved,archived_left,archived_right
             FROM run_history WHERE pair_id=?1 AND pair_id NOT IN (SELECT pair_id FROM pair_removal)
             ORDER BY started_ms DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![pair, limit], |row| {
            Ok(HistoryRow {
                started_ms: row.get(0)?,
                finished_ms: row.get(1)?,
                trigger: row.get(2)?,
                outcome: row.get(3)?,
                copied: row.get(4)?,
                updated: row.get(5)?,
                archived: row.get(6)?,
                recovered: row.get(7)?,
                conflicts: row.get(8)?,
                failures: row.get(9)?,
                archive: row.get(10)?,
                message: row.get(11)?,
                moved: row.get(12)?,
                archived_left: row.get(13)?,
                archived_right: row.get(14)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{location, remove_and_purge, values};
    use super::*;

    fn row(started_ms: i64) -> HistoryRow {
        HistoryRow {
            started_ms,
            finished_ms: started_ms + 5,
            trigger: "manual".into(),
            outcome: "completed".into(),
            copied: 1,
            moved: 0,
            updated: 0,
            archived: 0,
            recovered: 0,
            conflicts: 0,
            failures: 0,
            archive: None,
            message: None,
            archived_left: None,
            archived_right: None,
        }
    }

    #[test]
    fn history_keeps_the_newest_runs_and_goes_with_the_pair() {
        let (_directory, location) = location();
        let mut database = Database::open(&location).unwrap();
        let pair = database.create_pair(&values()).unwrap();
        for started in [30, 10, 20] {
            database.record_history(&pair.id, &row(started), 2).unwrap();
        }
        let kept: Vec<_> = database
            .history(&pair.id, 10)
            .unwrap()
            .iter()
            .map(|row| row.started_ms)
            .collect();
        assert_eq!(kept, [30, 20]);
        assert_eq!(database.history(&pair.id, 1).unwrap().len(), 1);
        // A run an older agent recorded has no archive counts.
        let stored = database.history(&pair.id, 10).unwrap();
        assert_eq!(
            (stored[0].archived_left, stored[0].archived_right),
            (None, None)
        );

        let mut counted = row(40);
        counted.archived_left = Some(0);
        counted.archived_right = Some(4);
        database.record_history(&pair.id, &counted, 2).unwrap();
        let stored = database.history(&pair.id, 10).unwrap();
        assert_eq!(
            (
                stored[0].started_ms,
                stored[0].archived_left,
                stored[0].archived_right
            ),
            (40, Some(0), Some(4))
        );

        let mut invalid = row(50);
        invalid.outcome = "maybe".into();
        assert!(database.record_history(&pair.id, &invalid, 2).is_err());
        let mut negative = row(60);
        negative.archived_right = Some(-1);
        assert!(database.record_history(&pair.id, &negative, 2).is_err());
        assert!(matches!(
            database.record_history(b"missing", &row(50), 2),
            Err(Error::PairNotFound)
        ));

        remove_and_purge(&mut database, &pair.id, pair.revision);
        assert!(database.history(&pair.id, 10).unwrap().is_empty());
    }
}
