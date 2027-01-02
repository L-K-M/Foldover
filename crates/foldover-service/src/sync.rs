//! Previews and runs as background jobs, at most one per pair. Clients start
//! a job, then poll its status; the result stays until the pair's next job.
//!
//! ```text
//! Idle ─start─▶ Working ─▶ Previewed | NeedsApproval | Finished | Undone | Failed
//!                  └─cancel─▶ Idle (before writing) or Finished (cancelled)
//! (agent start) ─▶ Interrupted ─cancel─▶ Idle
//!                       └─start─▶ Working
//! ```
//!
//! A writing run is admitted in the state database when it starts and
//! ended there when its result publishes, so a run that ended with the
//! agent shows as interrupted after a restart (ADR 0055).
//!
//! Jobs hold the engine lock only to read inputs and commit progress, so
//! configuration requests stay responsive during long runs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(test)]
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use foldover_engine::{
    Action, Approval, Commit, Completion, DeletionReview, Effort, Engine, InterruptedRun,
    KeepBothError, ObserveStep, PairRun, Preview, PreviewItem, Resume, RunContext, RunEnd,
    RunError, RunOutcome, RunProgress, RunReport, TargetRun, ThreadEffort, UndoReport, WritingRun,
    missing_side, reconnect,
};
use foldover_proto::local::RpcError;
use foldover_proto::local::{
    INTERNAL_ERROR, INVALID_PARAMS, PREVIEW_REQUIRED, ROOT_UNAVAILABLE, SYNC_BUSY, SYNC_ITEM_LIMIT,
    SyncAction, SyncConflict, SyncCounts, SyncDeletions, SyncFailure, SyncItem, SyncItemKind,
    SyncItemPage, SyncJob, SyncPairContext, SyncPreview, SyncProgress, SyncResult, SyncStatus,
    UndoResult,
};
use foldover_types::{
    ChangeKind, ConflictKind, EntryVersion, PairId, Resolution, ReviewToken, ScanControl, Side,
    Skip, SyncPath,
};

use crate::archive::ReadAhead;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Work {
    Preview,
    /// Interactive run; `ReviewToken` proves which preview the caller saw.
    Run(Approval, Option<ReviewToken>),
    /// Unattended: stops instead of asking when deletions need approval.
    Scheduled,
    /// Continue only the interruption chosen by the scheduler, keeping its
    /// original trigger, effort, revision checks and deletion policy.
    Resume(WritingRun),
    /// Undo the pair's newest writing run (ADR 0029).
    Undo,
}

impl Work {
    /// How hard this work may run (ADR 0054): what a person asked for runs
    /// at full effort; automatic syncs follow the person's setting, and an
    /// unreadable setting runs them gently.
    fn effort(self, engine: &Engine) -> Effort {
        match self {
            Self::Scheduled | Self::Resume(WritingRun::Scheduled) => {
                engine.automatic_effort().unwrap_or(Effort::Gentle)
            }
            Self::Preview | Self::Run(..) | Self::Resume(WritingRun::Manual) | Self::Undo => {
                Effort::Full
            }
        }
    }

    /// How a writing run is admitted (ADR 0055); previews and undos are
    /// not. Both kinds continue by themselves after the agent stops: a
    /// scheduled run as a scheduled one, a person's sync as `Resume`.
    fn admission(self) -> Option<(WritingRun, Resume)> {
        match self {
            Self::Run(..) => Some((WritingRun::Manual, Resume::Auto)),
            Self::Resume(run) => Some((run, Resume::Auto)),
            Self::Scheduled => Some((WritingRun::Scheduled, Resume::Auto)),
            Self::Preview | Self::Undo => None,
        }
    }

    /// Unattended work: it never replaces a result held for a person.
    fn unattended(self) -> bool {
        matches!(self, Self::Scheduled | Self::Resume(_))
    }

    fn job(self) -> SyncJob {
        match self {
            Self::Preview => SyncJob::Preview,
            Self::Run(..) | Self::Scheduled | Self::Resume(_) => SyncJob::Run,
            Self::Undo => SyncJob::Undo,
        }
    }
}

/// Unclean agent stops during a run, counting those during the runs it
/// continues, after which it no longer continues by itself: a run that
/// crashes the agent minutes in would otherwise restart it forever, as
/// crash-loop safe mode only counts quick successive crashes (ADR 0055).
const UNCLEAN_STOPS_BEFORE_HOLDING: u32 = 2;

/// Whether `run` stopped the agent uncleanly so often that it waits for a
/// person (ADR 0055).
fn crash_looping(run: &InterruptedRun) -> bool {
    run.unclean >= UNCLEAN_STOPS_BEFORE_HOLDING
}

/// Whether a job's run was admitted in the state database, so its result
/// ends the admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Admission {
    /// The previous checkpoint may still need to record writes under the previous admission.
    AfterTargetRecovery {
        run: WritingRun,
        resume: Resume,
        started: SystemTime,
    },
    Admitted,
    NotAdmitted,
}

/// Each side's version of a conflicted path; `None` when absent.
type ConflictVersions = (Option<EntryVersion>, Option<EntryVersion>);

/// The plan a person last saw: every item, for paging and for the
/// versions a choice binds to, and the whole preview a nonzero approval
/// must match (ADRs 0013, 0020, 0023).
struct Reviewed {
    revision: u64,
    /// Fingerprint of `plan`; clients present it to bind to this preview.
    token: ReviewToken,
    items: Vec<SyncItem>,
    plan: Preview,
}

impl Reviewed {
    fn from(preview: &Preview) -> Self {
        Self {
            revision: preview.revision(),
            token: preview.token(),
            items: preview.items().iter().map(wire_item).collect(),
            plan: preview.clone(),
        }
    }

    /// The item at `path`; items are in path order.
    fn item(&self, path: &SyncPath) -> Option<&PreviewItem> {
        let items = self.plan.items();
        let index = items.binary_search_by(|item| item.path().cmp(path)).ok()?;
        Some(&items[index])
    }
}

struct Job {
    status: SyncStatus,
    /// What a failed `status` leaves the schedule to do.
    after: AfterFailure,
    cancel: Arc<AtomicBool>,
    reviewed: Option<Reviewed>,
    /// The working job's counters; status requests read them live.
    progress: Arc<Progress>,
}

/// What a failed job leaves the pair's schedule to do.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum AfterFailure {
    /// Wait until a person syncs the pair (ADR 0022).
    #[default]
    Review,
    /// Run again when the schedule next comes due: another run kept a
    /// folder's lease, which needs no person (ADR 0032).
    Retry,
}

/// A job's result, as `spawn` publishes it.
struct Done {
    status: SyncStatus,
    reviewed: Option<Reviewed>,
    after: AfterFailure,
}

impl From<(SyncStatus, Option<Reviewed>)> for Done {
    fn from((status, reviewed): (SyncStatus, Option<Reviewed>)) -> Self {
        Self {
            status,
            reviewed,
            after: AfterFailure::Review,
        }
    }
}

/// How far a job has got, written by its run and read by status requests.
#[derive(Default)]
pub(crate) struct Progress {
    listed: AtomicU64,
    checked: AtomicU64,
    changes: AtomicU64,
    applied: AtomicU64,
    bytes: AtomicU64,
    copied: AtomicU64,
    /// When the apply phase started, for the copy rate a status reports.
    applying_since: Mutex<Option<Instant>>,
    waiting_for: Mutex<Option<String>>,
}

impl RunProgress for Progress {
    fn observed(&self, _: Side, step: ObserveStep) {
        let counter = match step {
            ObserveStep::Listed => &self.listed,
            ObserveStep::Checked => &self.checked,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn planned(&self, changes: u64, bytes: u64) {
        self.changes.store(changes, Ordering::Relaxed);
        self.bytes.store(bytes, Ordering::Relaxed);
        *self
            .applying_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    fn applied(&self, bytes: u64) {
        self.applied.fetch_add(1, Ordering::Relaxed);
        self.copied.fetch_add(bytes, Ordering::Relaxed);
    }

    fn waiting(&self, holder: Option<&str>) {
        *self
            .waiting_for
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = holder.map(str::to_owned);
    }
}

impl Progress {
    /// A burst of small files can give a wildly optimistic first estimate.
    const RATE_WARMUP: Duration = Duration::from_secs(2);

    fn wire(&self, now: Instant) -> SyncProgress {
        let read = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let copied = read(&self.copied);
        // The plan starts this job's clock after comparison and lease waits.
        // Keep fractional seconds so the ETA doesn't jump each whole second.
        let rate = self
            .applying_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map(|since| now.saturating_duration_since(since))
            .filter(|&elapsed| elapsed >= Self::RATE_WARMUP)
            .map_or(0, |elapsed| {
                (u128::from(copied) * Duration::from_secs(1).as_nanos() / elapsed.as_nanos()) as u64
            });
        SyncProgress {
            listed: read(&self.listed),
            checked: read(&self.checked),
            changes: read(&self.changes),
            applied: read(&self.applied),
            bytes: read(&self.bytes),
            copied,
            rate,
            waiting_for: self
                .waiting_for
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }
}

/// What a job start hands its run.
struct Claim {
    /// The review the replaced job held.
    held: Option<Reviewed>,
    progress: Arc<Progress>,
    /// The status stored under the lock, to answer the start request
    /// with: a fast job can publish its result before `status(id)` is
    /// re-read, so the acknowledgment is the claim-time value.
    acknowledged: SyncStatus,
}

/// Keeps configuration edits and other starts out while a job activates a
/// deferred pair update and captures the exact active presentation.
struct ClaimReservation {
    jobs: Arc<Jobs>,
    id: PairId,
    work: Work,
    cancel: Arc<AtomicBool>,
    active: bool,
}

#[derive(Clone, Copy)]
enum MutationScope {
    Idle,
    Settings,
}

#[derive(Default)]
struct State {
    jobs: HashMap<PairId, Job>,
    /// The interrupted run an agent start found for each pair, until a job
    /// takes its place or a person declines it (ADR 0055): what started
    /// it, so the scheduler continues it as the same kind of run, the pair
    /// revision it ran under, and its unclean stops.
    interrupted: HashMap<PairId, InterruptedRun>,
    /// Pairs whose configuration is being replaced refuse new job claims.
    mutating: HashSet<PairId>,
    /// Pairs between a successful claim check and Working publication.
    /// Own cancellation here until the published job can receive it.
    claiming: HashMap<PairId, Arc<AtomicBool>>,
}

#[derive(Default)]
pub(crate) struct Jobs {
    state: Mutex<State>,
    purge: Arc<crate::purge::Purger>,
    /// Archive listings kept between pages; what changes archives drops them.
    read_ahead: ReadAhead,
    /// Test-only rendezvous inside a mutating pair command.
    #[cfg(test)]
    mutation_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    /// Holds a claimed job before its worker reads configuration.
    #[cfg(test)]
    job_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

impl Jobs {
    pub(crate) fn with_purger(purge: Arc<crate::purge::Purger>) -> Self {
        Self {
            purge,
            ..Self::default()
        }
    }
    pub(crate) fn read_ahead(&self) -> &ReadAhead {
        &self.read_ahead
    }

    /// Show the runs an agent start found interrupted (ADR 0055). Called
    /// before any job can start, so it replaces no job's result. A
    /// person's sync continues only under the settings they started it
    /// with: `revisions` holds each pair's active revision.
    pub(crate) fn load_interrupted(
        &self,
        runs: &[InterruptedRun],
        revisions: &HashMap<PairId, u64>,
    ) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for run in runs {
            let settings_kept = match run.run {
                WritingRun::Scheduled => true,
                WritingRun::Manual => revisions.get(&run.pair) == Some(&run.revision),
            };
            let started = run
                .started
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| {
                    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
                });
            let status = SyncStatus::Interrupted {
                started,
                resumes: run.resume == Resume::Auto && !crash_looping(run) && settings_kept,
            };
            state.interrupted.insert(run.pair, *run);
            state.jobs.insert(
                run.pair,
                Job {
                    status,
                    after: AfterFailure::Review,
                    cancel: Arc::new(AtomicBool::new(false)),
                    reviewed: None,
                    progress: Arc::default(),
                },
            );
        }
    }

    /// Pairs whose interrupted run continues by itself, with the work
    /// that continues it.
    pub(crate) fn resumable(&self) -> HashMap<PairId, Work> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .jobs
            .iter()
            .filter(|(_, job)| matches!(job.status, SyncStatus::Interrupted { resumes: true, .. }))
            .filter_map(|(id, _)| {
                state
                    .interrupted
                    .get(id)
                    .map(|run| (*id, Work::Resume(run.run)))
            })
            .collect()
    }

    /// A person's decision holds ordinary scheduled work as well as continuation.
    pub(crate) fn held_interruptions(&self) -> HashSet<PairId> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .jobs
            .iter()
            .filter_map(|(id, job)| {
                matches!(job.status, SyncStatus::Interrupted { resumes: false, .. }).then_some(*id)
            })
            .collect()
    }

    /// The revision the pair's interrupted run ran under.
    fn interrupted_revision(&self, id: PairId) -> Option<u64> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.interrupted.get(&id).map(|run| run.revision)
    }

    /// The pair's interrupted run no longer continues by itself.
    fn hold_interrupted(&self, id: PairId) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(job) = state.jobs.get_mut(&id)
            && let SyncStatus::Interrupted { resumes, .. } = &mut job.status
        {
            *resumes = false;
        }
    }

    pub(crate) fn is_interrupted(&self, id: PairId) -> bool {
        matches!(self.status(id), SyncStatus::Interrupted { .. })
    }

    /// Show the pair idle once a person declined its interrupted run;
    /// false when a job replaced that status meanwhile or is starting.
    pub(crate) fn clear_interrupted(&self, id: PairId) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // A start holding a claim still shows the interrupted job until it
        // publishes its own; the caller must cancel that start instead.
        if state.claiming.contains_key(&id) {
            return false;
        }
        if !matches!(
            state.jobs.get(&id).map(|job| &job.status),
            Some(SyncStatus::Interrupted { .. })
        ) {
            return false;
        }
        state.jobs.remove(&id);
        state.interrupted.remove(&id);
        true
    }

    pub(crate) fn is_working(&self, id: PairId) -> bool {
        matches!(self.status(id), SyncStatus::Working { .. })
    }

    pub(crate) fn status(&self, id: PairId) -> SyncStatus {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(job) = state.jobs.get(&id) else {
            return SyncStatus::Idle;
        };
        match &job.status {
            SyncStatus::Working {
                job: work, pair, ..
            } => SyncStatus::Working {
                job: *work,
                cancelling: job.cancel.load(Ordering::Relaxed),
                progress: job.progress.wire(Instant::now()),
                pair: pair.clone(),
            },
            status => status.clone(),
        }
    }

    /// Record a choice for a conflict in the pair's latest preview. The
    /// pair's mutation reservation spans the check and the write, so a
    /// job or configuration change cannot start in between.
    pub(crate) fn resolve(
        self: &Arc<Self>,
        engine: &Mutex<Engine>,
        id: PairId,
        path: &SyncPath,
        keep: Side,
        token: Option<ReviewToken>,
    ) -> Result<(), RpcError> {
        let _mutation = self.mutation(id)?;
        #[cfg(test)]
        self.wait_mutation_gate();
        self.resolve_reviewed(engine, id, path, keep, token)
    }

    /// `resolve` with the pair's mutation reservation already held.
    fn resolve_reviewed(
        &self,
        engine: &Mutex<Engine>,
        id: PairId,
        path: &SyncPath,
        keep: Side,
        token: Option<ReviewToken>,
    ) -> Result<(), RpcError> {
        let (revision, _, (left, right)) = self.choice(engine, id, path, token)?;
        engine
            .lock()
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
            .record_resolution(id, revision, path, Resolution::new(keep, left, right))
            .map_err(crate::engine_error)
    }

    /// Save the right folder's version of a both-changed conflict beside
    /// it, then keep the left folder's at the path; the next run syncs both.
    pub(crate) fn keep_both(
        self: &Arc<Self>,
        engine: &Mutex<Engine>,
        id: PairId,
        path: &SyncPath,
        token: Option<ReviewToken>,
    ) -> Result<(), RpcError> {
        let _mutation = self.mutation(id)?;
        #[cfg(test)]
        self.wait_mutation_gate();
        let (revision, action, (_, right)) = self.choice(engine, id, path, token)?;
        let (Action::Conflict(ConflictKind::BothChanged), Some(right)) = (action, right) else {
            return Err(RpcError::new(
                INVALID_PARAMS,
                "Keep both applies to files changed in both folders",
            ));
        };
        let pair = engine
            .lock()
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
            .pair(id)
            .map_err(crate::engine_error)?;
        // The token still matches the held preview after a configuration
        // change — the review is kept until the next job — so the revision
        // must be checked before keep-both writes into the new roots. The
        // reservation already held stops a change racing this copy.
        if pair.revision() != revision {
            return Err(RpcError::new(
                PREVIEW_REQUIRED,
                "The pair changed since that preview; preview again",
            ));
        }
        let reach = engine
            .lock()
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
            .reach();
        foldover_engine::keep_both(&pair, &reach, path, right, &mut || ScanControl::Continue)
            .map_err(|error| match error {
                KeepBothError::Changed(_) => RpcError::new(PREVIEW_REQUIRED, error.to_string()),
                error => RpcError::new(ROOT_UNAVAILABLE, error.to_string()),
            })?;
        // The reservation is already held: resolve through it, not a
        // second `mutation` call, which would refuse its own marker.
        self.resolve_reviewed(engine, id, path, Side::Left, token)
    }

    /// Leave a previewed change alone in the pair's next run, while both
    /// sides still hold what the person saw (PLAN.md §3.8, skip once).
    pub(crate) fn skip(
        self: &Arc<Self>,
        engine: &Mutex<Engine>,
        id: PairId,
        path: &SyncPath,
        token: Option<ReviewToken>,
    ) -> Result<(), RpcError> {
        let _mutation = self.mutation(id)?;
        let (_, _, (left, right)) = self.choice(engine, id, path, token)?;
        // Stored, so the choice outlives an agent restart and a run
        // continuing an interrupted one honors it (ADR 0055).
        engine
            .lock()
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
            .record_skip(id, path, Skip::new(left, right))
            .map_err(crate::engine_error)
    }

    /// A change or conflict from the pair's latest preview, while no job
    /// works. `token` must name that preview, so a choice cannot follow a
    /// newer plan the caller never saw. Blocked items wait for the
    /// conflict above them.
    fn choice(
        &self,
        engine: &Mutex<Engine>,
        id: PairId,
        path: &SyncPath,
        token: Option<ReviewToken>,
    ) -> Result<(u64, Action, ConflictVersions), RpcError> {
        let stale = || {
            RpcError::new(
                PREVIEW_REQUIRED,
                "This change is not in the pair's latest preview; preview again",
            )
        };
        let revision = engine
            .lock()
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
            .pair(id)
            .map_err(crate::engine_error)?
            .revision();
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let job = state.jobs.get(&id).ok_or_else(stale)?;
        if matches!(job.status, SyncStatus::Working { .. }) {
            return Err(RpcError::new(
                SYNC_BUSY,
                "Wait for the current preview or sync to finish",
            ));
        }
        let reviewed = job.reviewed.as_ref().ok_or_else(stale)?;
        if token != Some(reviewed.token) || reviewed.revision != revision {
            return Err(stale());
        }
        let item = reviewed.item(path).ok_or_else(stale)?;
        if item.action() == Action::Blocked {
            return Err(RpcError::new(
                INVALID_PARAMS,
                "Resolve the conflict above this item first",
            ));
        }
        // Keeping a side would only collide again; a rename resolves it.
        if item.action() == Action::Conflict(ConflictKind::NameClash) {
            return Err(RpcError::new(
                INVALID_PARAMS,
                "Rename one of the items whose names clash, then preview again",
            ));
        }
        Ok((reviewed.revision, item.action(), item.versions()))
    }

    /// A page of the latest preview's items after `after`, optionally of
    /// one kind. `token` must name that preview, and the preview must be
    /// for the pair's current revision; the engine lock is taken before
    /// the jobs lock, never inside it.
    pub(crate) fn items(
        &self,
        engine: &Mutex<Engine>,
        id: PairId,
        token: Option<ReviewToken>,
        after: Option<&[u8]>,
        kind: Option<SyncItemKind>,
    ) -> Result<SyncItemPage, RpcError> {
        let stale = || RpcError::new(PREVIEW_REQUIRED, "Preview the pair first");
        let revision = engine
            .lock()
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
            .pair(id)
            .map_err(crate::engine_error)?
            .revision();
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let reviewed = state
            .jobs
            .get(&id)
            .and_then(|job| job.reviewed.as_ref())
            .ok_or_else(stale)?;
        if token != Some(reviewed.token) || reviewed.revision != revision {
            return Err(RpcError::new(
                PREVIEW_REQUIRED,
                "The pair changed since that preview; preview again",
            ));
        }
        // Items are in path order, so the cursor is a binary search.
        let start = after.map_or(0, |after| {
            reviewed
                .items
                .partition_point(|item| item.path.as_slice() <= after)
        });
        let mut matching = reviewed.items[start..]
            .iter()
            .filter(|item| kind.is_none_or(|kind| kind == SyncItemKind::of(&item.action)));
        let items: Vec<_> = matching.by_ref().take(SYNC_ITEM_LIMIT).cloned().collect();
        Ok(SyncItemPage {
            items,
            more: matching.next().is_some(),
        })
    }

    /// Show that an unattended run waits for a missing folder. A working
    /// job, a result a person is reviewing, and a pair whose
    /// configuration is changing keep their state; earlier conflicts
    /// stay resolvable.
    pub(crate) fn wait_for(&self, id: PairId, side: Side) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.mutating.contains(&id) || state.claiming.contains_key(&id) {
            return;
        }
        let waiting = SyncStatus::Waiting { side: side.into() };
        match state.jobs.get_mut(&id) {
            Some(job)
                if matches!(
                    job.status,
                    SyncStatus::Working { .. }
                        | SyncStatus::Previewed { .. }
                        | SyncStatus::NeedsApproval { .. }
                        | SyncStatus::Undone { .. }
                        | SyncStatus::Failed { .. }
                        | SyncStatus::Interrupted { .. }
                ) => {}
            Some(job) => job.status = waiting,
            None => {
                state.jobs.insert(
                    id,
                    Job {
                        status: waiting,
                        after: AfterFailure::Review,
                        cancel: Arc::new(AtomicBool::new(false)),
                        reviewed: None,
                        progress: Arc::default(),
                    },
                );
            }
        }
    }

    /// Pairs with a preview, sync or undo starting or running.
    pub(crate) fn busy(&self) -> HashSet<PairId> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let working = state
            .jobs
            .iter()
            .filter(|(_, job)| matches!(job.status, SyncStatus::Working { .. }))
            .map(|(id, _)| *id);
        state.claiming.keys().copied().chain(working).collect()
    }

    pub(crate) fn cancel(&self, id: PairId) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cancel) = state.claiming.get(&id) {
            cancel.store(true, Ordering::Relaxed);
        } else if let Some(job) = state.jobs.get(&id) {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Start a job and run it on the blocking pool.
    pub(crate) fn start(
        self: &Arc<Self>,
        engine: &Arc<Mutex<Engine>>,
        id: PairId,
        work: Work,
    ) -> Result<SyncStatus, RpcError> {
        let reservation = self.reserve_claim(id, work)?;
        let cancel = Arc::clone(&reservation.cancel);
        // A person's sync continues only under the settings it ran with.
        let resumed_revision = match work {
            Work::Resume(WritingRun::Manual) => self.interrupted_revision(id),
            _ => None,
        };
        // One start time for the admission and the run's history row.
        let started = SystemTime::now();
        // Activation and claiming use the same engine-lock boundary as
        // configuration writes. A later edit is staged and cannot change
        // the active settings before this job's worker reads its inputs.
        let mut engine_guard = engine
            .lock()
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?;
        let activation = engine_guard
            .activate_pair_update(id)
            .map_err(|error| error.to_string());
        let pair = engine_guard.active_pair(id).map_err(crate::engine_error)?;
        // A setting saved while it ran takes effect at this activation;
        // the person's sync then waits for them (ADR 0055).
        if matches!(work, Work::Resume(WritingRun::Manual))
            && resumed_revision != Some(pair.revision())
        {
            drop(engine_guard);
            drop(reservation);
            self.hold_interrupted(id);
            return Err(RpcError::new(
                SYNC_BUSY,
                "The pair's settings changed since its sync was interrupted",
            ));
        }
        // Changes a person chose to leave alone; spent by the run that
        // executes.
        let skips = engine_guard.skips(id).map_err(crate::engine_error)?;
        // Admitted under the engine lock, which the jobs lock never spans.
        // Best effort: without the record the run still runs, it just
        // cannot show as interrupted or keep its journal for a successor.
        let admission = match (&activation, work.admission()) {
            (Ok(()), Some((run, resume))) if TargetRun::uses_target_catalog(&pair) => {
                Admission::AfterTargetRecovery {
                    run,
                    resume,
                    started,
                }
            }
            (Ok(()), Some((run, resume))) => {
                match engine_guard.admit_run(id, started, run, pair.revision(), resume) {
                    Ok(()) => Admission::Admitted,
                    Err(error) => {
                        eprintln!("foldoverd: the run's start cannot be recorded: {error}");
                        Admission::NotAdmitted
                    }
                }
            }
            _ => Admission::NotAdmitted,
        };
        // A job that is not admitted, a preview or an undo, takes the
        // place of an interrupted run all the same. End that run's row, or
        // the next agent start would show the pair interrupted again and
        // continue a sync this job replaced. Its journal stays for the
        // next run.
        if admission == Admission::NotAdmitted
            && let Err(error) = engine_guard.end_interrupted(id)
        {
            eprintln!("foldoverd: the interrupted run's end cannot be recorded: {error}");
        }
        drop(engine_guard);
        // Publish only after activation and capture. A status poll therefore
        // sees either the old terminal state or this exact active context.
        let claim = reservation.publish(SyncPairContext::from(&pair));
        let Claim {
            held,
            progress,
            acknowledged,
        } = claim;
        let engine = Arc::clone(engine);
        let jobs = Arc::clone(self);
        self.spawn(id, Some(Arc::clone(&engine)), admission, move |admission| {
            #[cfg(test)]
            jobs.wait_job_gate();
            let done = match activation {
                Ok(()) => perform(
                    &engine,
                    id,
                    work,
                    &cancel,
                    held,
                    skips,
                    &progress,
                    &jobs.purge,
                    admission,
                ),
                Err(message) => (SyncStatus::Failed { message }, None).into(),
            };
            crate::history::record(&engine, id, work, started, &done.status);
            // A skip lasts one executed run.
            if matches!(done.status, SyncStatus::Finished { .. })
                && let Err(error) = engine
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .spend_skips(id)
            {
                eprintln!("foldoverd: the run's skips cannot be spent: {error}");
            }
            done
        });
        Ok(acknowledged)
    }

    /// Hold a claim on `id` as a start does before it publishes its job,
    /// with the claim's cancel flag, until the returned guard drops.
    #[cfg(test)]
    pub(crate) fn hold_claim(
        self: &Arc<Self>,
        id: PairId,
        work: Work,
    ) -> (Arc<AtomicBool>, Box<dyn std::any::Any>) {
        let reservation = self
            .reserve_claim(id, work)
            .expect("the pair can be claimed");
        (Arc::clone(&reservation.cancel), Box::new(reservation))
    }

    /// Start a test-provided job through the same claim and publish path.
    #[cfg(test)]
    fn start_with(
        self: &Arc<Self>,
        id: PairId,
        work: Work,
        pair: SyncPairContext,
        run: impl FnOnce() -> (SyncStatus, Option<Reviewed>) + Send + 'static,
    ) -> Result<SyncStatus, RpcError> {
        let reservation = self.reserve_claim(id, work)?;
        let acknowledged = reservation.publish(pair).acknowledged;
        self.spawn(id, None, Admission::NotAdmitted, move |_| run().into());
        Ok(acknowledged)
    }

    /// Record a failure because another run kept a folder's lease, as a
    /// run's would be, for scheduler tests.
    #[cfg(test)]
    pub(crate) fn force_busy_failure(&self, id: PairId, message: &str) {
        self.force_status(
            id,
            SyncStatus::Failed {
                message: message.into(),
            },
        );
        if let Some(job) = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .jobs
            .get_mut(&id)
        {
            job.after = AfterFailure::Retry;
        }
    }

    /// Overwrite the pair's recorded status, for job state machine tests.
    #[cfg(test)]
    pub(crate) fn force_status(&self, id: PairId, status: SyncStatus) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .jobs
            .insert(
                id,
                Job {
                    status,
                    after: AfterFailure::Review,
                    cancel: Arc::new(AtomicBool::new(false)),
                    reviewed: None,
                    progress: Arc::default(),
                },
            );
    }

    /// Park the next mutating pair command after its reservation and before the
    /// engine write. Returns a reached receiver and a release sender.
    #[cfg(test)]
    pub(crate) fn gate_mutation(&self) -> (Receiver<()>, Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *self
            .mutation_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((reached, release));
        (reached_rx, release_tx)
    }

    #[cfg(test)]
    pub(crate) fn gate_job(&self) -> (Receiver<()>, Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *self.job_gate.lock().unwrap() = Some((reached, release));
        (reached_rx, release_tx)
    }

    #[cfg(test)]
    fn wait_job_gate(&self) {
        if let Some((reached, release)) = self.job_gate.lock().unwrap().take() {
            let _ = reached.send(());
            let _ = release.recv_timeout(std::time::Duration::from_secs(10));
        }
    }

    /// Wait on the rendezvous armed by `gate_mutation`, if any.
    #[cfg(test)]
    pub(crate) fn wait_mutation_gate(&self) {
        let gate = self
            .mutation_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((reached, release)) = gate {
            let _ = reached.send(());
            let _ = release.recv();
        }
    }

    /// Reserve the pair for an operation that requires no running job.
    /// New claims are refused until the returned guard
    /// drops; the reservation is made under the same lock as job claims, so
    /// a job cannot start between the busy check and the write that follows.
    pub(crate) fn mutation(self: &Arc<Self>, id: PairId) -> Result<Mutation, RpcError> {
        self.reserve(id, MutationScope::Idle)
    }

    /// Edits may coexist with a running job, but reserve the pair against
    /// new claims and other mutations until the saved write completes.
    pub(crate) fn editing(self: &Arc<Self>, id: PairId) -> Result<Mutation, RpcError> {
        self.reserve(id, MutationScope::Settings)
    }

    fn reserve(self: &Arc<Self>, id: PairId, scope: MutationScope) -> Result<Mutation, RpcError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.mutating.contains(&id)
            || state.claiming.contains_key(&id)
            || matches!(scope, MutationScope::Idle)
                && matches!(
                    state.jobs.get(&id).map(|job| &job.status),
                    Some(SyncStatus::Working { .. })
                )
        {
            return Err(RpcError::new(
                SYNC_BUSY,
                "Wait for the current preview or sync to finish",
            ));
        }
        state.mutating.insert(id);
        Ok(Mutation {
            jobs: Arc::clone(self),
            id,
        })
    }

    /// Reserve the pair for `work` while a job runs. Unattended work never
    /// replaces a result held for a person's decision. Failed runs retry at
    /// the next cadence; an optional preview alone does not suspend the pair's
    /// schedule.
    fn reserve_claim(
        self: &Arc<Self>,
        id: PairId,
        work: Work,
    ) -> Result<ClaimReservation, RpcError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let blocked = if state.mutating.contains(&id) {
            Some("The pair's configuration is changing")
        } else if state.claiming.contains_key(&id) {
            Some("This pair already has a preview or sync starting")
        } else if let Work::Resume(trigger) = work
            && !(matches!(
                state.jobs.get(&id).map(|job| &job.status),
                Some(SyncStatus::Interrupted { resumes: true, .. })
            ) && state
                .interrupted
                .get(&id)
                .is_some_and(|run| run.run == trigger))
        {
            // A tick can outlive a dismissal, a settings change or a newer job.
            Some("The interrupted sync no longer continues by itself")
        } else if matches!(work, Work::Scheduled) && state.interrupted.contains_key(&id) {
            Some("The pair's schedule waits for its interrupted sync")
        } else {
            match state.jobs.get(&id).map(|job| (&job.status, job.after)) {
                Some((SyncStatus::Working { .. }, _)) => {
                    Some("This pair already has a preview or sync in progress")
                }
                // A failed run is tried again when the schedule next comes
                // due, whether another run kept a folder's lease (ADR 0032)
                // or the attempt itself errored: the attempt owns its
                // cadence, then the scheduler retries without requiring a
                // manual sync.
                Some((SyncStatus::Failed { .. }, _)) if work.unattended() => None,
                Some((SyncStatus::Failed { .. }, AfterFailure::Retry)) => None,
                // An undo waits too: an unattended run would redo it unseen.
                Some((SyncStatus::NeedsApproval { .. } | SyncStatus::Undone { .. }, _))
                    if work.unattended() =>
                {
                    Some("The pair needs a manual sync before its schedule can continue")
                }
                _ => None,
            }
        };
        if let Some(message) = blocked {
            return Err(RpcError::new(SYNC_BUSY, message));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        state.claiming.insert(id, Arc::clone(&cancel));
        Ok(ClaimReservation {
            jobs: Arc::clone(self),
            id,
            work,
            cancel,
            active: true,
        })
    }

    fn publish_claim(&self, id: PairId, work: Work, pair: SyncPairContext) -> Claim {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let cancel = state
            .claiming
            .remove(&id)
            .expect("claim reservation must be held");
        // The job replaces any interrupted one; what started that one no
        // longer describes the pair.
        state.interrupted.remove(&id);
        let progress = Arc::new(Progress::default());
        let acknowledged = SyncStatus::Working {
            job: work.job(),
            cancelling: cancel.load(Ordering::Relaxed),
            progress: SyncProgress::default(),
            pair,
        };
        // The replaced job's held review is spent by this attempt: it moves
        // to the caller so a run can prove its plan is unchanged, and the
        // job's own result replaces it when published.
        let held = state
            .jobs
            .insert(
                id,
                Job {
                    status: acknowledged.clone(),
                    after: AfterFailure::Review,
                    cancel,
                    reviewed: None,
                    progress: Arc::clone(&progress),
                },
            )
            .and_then(|previous| previous.reviewed);
        drop(state);
        // The job may archive or prune; the listing must not outlive that.
        self.read_ahead.forget(id);
        Claim {
            held,
            progress,
            acknowledged,
        }
    }

    /// Run `run` on the blocking pool and publish its result. A panic
    /// publishes an explicit failure, never success and never a job that
    /// stays Working, so the pair can take a later job. Any result ends an
    /// admitted run: one that finished or a person cancelled is spent;
    /// any other keeps its journal for the next run, and none is resumed.
    fn spawn(
        self: &Arc<Self>,
        id: PairId,
        engine: Option<Arc<Mutex<Engine>>>,
        mut admission: Admission,
        run: impl FnOnce(&mut Admission) -> Done + Send + 'static,
    ) {
        let jobs = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let crashed = || {
                Done::from((
                    SyncStatus::Failed {
                        message: "The job crashed; see the agent log".into(),
                    },
                    None,
                ))
            };
            let Done {
                mut status,
                mut reviewed,
                mut after,
            } = catch_unwind(AssertUnwindSafe(|| run(&mut admission)))
                .unwrap_or_else(|_| crashed());
            // Before the result shows, for a client that lists once it does:
            // a walk during the job may have kept what the job then changed.
            jobs.read_ahead.forget(id);
            // The engine guard spans activation and publication. An edit
            // cannot see the old job Working after activation and leave
            // a replacement stranded. No jobs lock spans database work.
            let mut engine = engine.as_ref().map(|engine| engine.lock());
            // A poisoned lock still guards a consistent store, as for the
            // run's commits: a run that ends after a panic poisoned it
            // ended here all the same, and must not be found running, and
            // continued, at the next agent start.
            let store = match engine.as_mut() {
                Some(Ok(engine)) => Some(&mut **engine),
                Some(Err(poisoned)) => Some(&mut **poisoned.get_mut()),
                None => None,
            };
            if let Some(store) = store {
                let result = match admission {
                    Admission::Admitted => {
                        let end = match status {
                            SyncStatus::Finished { .. } | SyncStatus::Idle => RunEnd::Spent,
                            _ => RunEnd::Kept,
                        };
                        store.end_run(id, end)
                    }
                    // Opening the target failed. Preserve the old journal for the next
                    // attempt, but a later startup must not resume this replaced job.
                    Admission::AfterTargetRecovery { .. } => store.end_interrupted(id),
                    Admission::NotAdmitted => Ok(()),
                };
                if let Err(error) = result {
                    eprintln!("foldoverd: the run's end cannot be recorded: {error}");
                }
            }
            let activation = match engine.as_mut() {
                Some(Ok(engine)) => engine
                    .activate_pair_update(id)
                    .map_err(|error| error.to_string()),
                Some(Err(_)) => Err("The sync engine failed".into()),
                None => Ok(()),
            };
            if let Err(message) = activation {
                status = SyncStatus::Failed { message };
                reviewed = None;
                after = AfterFailure::Review;
            }
            let mut state = jobs.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(job) = state.jobs.get_mut(&id) {
                job.status = status;
                job.reviewed = reviewed;
                job.after = after;
            }
        });
    }
}

impl ClaimReservation {
    fn publish(mut self, pair: SyncPairContext) -> Claim {
        let claim = self.jobs.publish_claim(self.id, self.work, pair);
        self.active = false;
        claim
    }
}

impl Drop for ClaimReservation {
    fn drop(&mut self) {
        if self.active {
            self.jobs
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .claiming
                .remove(&self.id);
        }
    }
}

/// Holds a pair's mutation reservation; dropping allows job claims again.
pub(crate) struct Mutation {
    jobs: Arc<Jobs>,
    id: PairId,
}

impl Drop for Mutation {
    fn drop(&mut self) {
        self.jobs.read_ahead.forget(self.id);
        self.jobs
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mutating
            .remove(&self.id);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "The worker receives captured job inputs and the shared cleanup wakeup"
)]
fn perform(
    engine: &Arc<Mutex<Engine>>,
    id: PairId,
    work: Work,
    cancel: &AtomicBool,
    held: Option<Reviewed>,
    skips: BTreeMap<SyncPath, Skip>,
    progress: &Progress,
    purger: &crate::purge::Purger,
    admission: &mut Admission,
) -> Done {
    let failed = |message: String| Done::from((SyncStatus::Failed { message }, None));
    let (captured, effort) = match engine.lock() {
        Ok(mut engine) => (
            engine
                .begin_target_catalog(id)
                .and_then(|()| engine.capture_run_inputs(id))
                .and_then(|pending| engine.mounts(id).map(|mounts| (pending, mounts))),
            work.effort(&engine),
        ),
        Err(_) => return failed("The sync engine failed".into()),
    };
    // This thread's share of the run: decoding, the walk, planning and
    // commits. Readers and copy workers enter the effort themselves.
    let _effort = ThreadEffort::enter(effort);
    let (pending, mounts) = match captured {
        Ok(captured) => captured,
        Err(error) => return failed(error.to_string()),
    };
    // Reconnect before reading the catalog, which now lives on the target.
    if !matches!(work, Work::Scheduled | Work::Resume(WritingRun::Scheduled))
        && let Some(side) = missing_side(pending.configuration(), pending.reach())
        && let Some(source) = mounts.side(side)
    {
        reconnect(pending.configuration(), side, source, pending.reach());
    }
    let revision = pending.configuration().revision();
    let mut control = || {
        if cancel.load(Ordering::Relaxed) {
            ScanControl::Cancel
        } else {
            ScanControl::Continue
        }
    };
    let mut target = match TargetRun::open(&pending, &mut control) {
        Ok(target) => target,
        Err(error) => return failed(error.to_string()),
    };
    let decoded = match &target {
        Some(target) => target.decode(pending, &mut control),
        None => pending.decode(),
    };
    let inputs = match decoded {
        Ok(inputs) => inputs.with_skips(skips).with_effort(effort),
        Err(error) => return failed(error.to_string()),
    };
    let mut acknowledge = |expected: &_, next: &_, spent: &[_], effect| {
        engine
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .acknowledge_target_catalog(id, revision, expected, next, spent, effect)
    };
    if let Some(target) = &mut target {
        if let Err(error) = target.acknowledge(&mut acknowledge) {
            return failed(error.to_string());
        }
        // Recovery can mark the previous run as having written. Replacing its
        // admission any earlier would drop those writes from a resumed run's Undo.
        if let Admission::AfterTargetRecovery {
            run,
            resume,
            started,
        } = *admission
        {
            let mut engine = engine.lock().unwrap_or_else(PoisonError::into_inner);
            if let Err(error) = engine.admit_run(id, started, run, revision, resume) {
                return failed(error.to_string());
            }
            *admission = Admission::Admitted;
            match engine.target_journal_continuation(id) {
                Ok(continuation) => target.set_journal_continuation(continuation),
                Err(error) => return failed(error.to_string()),
            }
        }
        // The pinned legacy reader dropped with pending. Reclaim old rows in
        // bounded background steps while this job continues against the target.
        purger.wake();
    }
    let journal = match work {
        Work::Undo => {
            let result = match &target {
                Some(target) => target.journal(),
                None => engine
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .journal(id),
            };
            match result {
                Ok(Some(journal)) => Some(journal),
                Ok(None) => return failed(RunError::NothingToUndo.to_string()),
                Err(error) => return failed(error.to_string()),
            }
        }
        Work::Preview | Work::Run(..) | Work::Scheduled | Work::Resume(_) => None,
    };
    let catalog_files = target.as_ref().map(TargetRun::files);
    let lease_error = std::cell::RefCell::new(None);
    let mut control = || {
        if let Some(files) = &catalog_files
            && let Err(error) = files.tick()
        {
            *lease_error.borrow_mut() = Some(error.to_string());
            return ScanControl::Cancel;
        }
        if cancel.load(Ordering::Relaxed) {
            ScanControl::Cancel
        } else {
            ScanControl::Continue
        }
    };
    let run = match PairRun::prepare(inputs, &mut control, progress) {
        Ok(run) => run,
        // Nothing was written yet.
        Err(RunError::Cancelled) => {
            return match lease_error.borrow_mut().take() {
                Some(error) => failed(error),
                None => (SyncStatus::Idle, None).into(),
            };
        }
        Err(error) => return failed(error.to_string()),
    };
    // Informational, like the snapshots below.
    let sources = run.mount_sources();
    if sources != mounts {
        let _ = engine
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record_mounts(id, run.revision(), &sources);
    }
    // A cache: a failed store only means the next run rereads more data.
    // The effective observation streams straight into the database; it is
    // never collected into a second whole-tree vector here.
    for side in [Side::Left, Side::Right] {
        if !run.snapshot_changed(side) {
            continue;
        }
        if let Some(target) = &mut target {
            if let Err(error) = target.snapshot(side, run.snapshot_iter(side), &mut acknowledge) {
                return failed(error.to_string());
            }
        } else {
            let _ = engine
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .store_snapshot_iter(id, run.revision(), side, run.snapshot_iter(side));
        }
    }
    // A panic elsewhere cannot leave a half-applied transaction, so a
    // poisoned lock still guards a consistent store.
    let mut commit = |revision: u64, commit: Commit<'_>| {
        if let Some(target) = &mut target {
            if matches!(commit, Commit::Identities { .. }) {
                return engine
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .commit_run(id, revision, commit);
            }
            if matches!(commit, Commit::Undoing { .. }) {
                engine
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .hold_target_undo(id, revision)?;
            }
            target.commit(commit, &mut acknowledge)
        } else {
            engine
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .commit_run(id, revision, commit)
        }
    };
    let (approval, context) = match work {
        Work::Undo => {
            let Some(journal) = journal else {
                return failed(RunError::NothingToUndo.to_string());
            };
            let outcome = run.undo(journal, SystemTime::now(), &mut commit, &mut control);
            if let Some(error) = lease_error.borrow_mut().take() {
                return failed(error);
            }
            return match outcome {
                Ok(report) => (
                    SyncStatus::Undone {
                        result: undone(&report),
                    },
                    None,
                )
                    .into(),
                Err(error) => failed(error.to_string()),
            };
        }
        Work::Preview => {
            let planned = run.preview();
            let status = SyncStatus::Previewed {
                preview: preview(&planned),
            };
            return (status, Some(Reviewed::from(&planned))).into();
        }
        Work::Run(approval, token) => {
            let planned = (held.is_some() || token.is_some() || approval.approves_anything())
                .then(|| run.preview());
            // ADR 0013: approval binds to the exact reviewed plan. A run is
            // reviewed only when the presented token names the held preview
            // and that plan still equals the fresh one. Any presented token
            // or nonzero approval without both stops with the fresh plan
            // instead of touching either folder.
            let reviewed = held
                .as_ref()
                .zip(planned.as_ref())
                .is_some_and(|(held, planned)| {
                    held.plan == *planned && token.is_some_and(|token| token == held.token)
                });
            if !reviewed && (token.is_some() || approval.approves_anything()) {
                let planned = planned.expect("presented approval builds a fresh preview");
                return (
                    SyncStatus::NeedsApproval {
                        preview: preview(&planned),
                    },
                    Some(Reviewed::from(&planned)),
                )
                    .into();
            }
            (
                approval,
                if reviewed {
                    RunContext::Reviewed
                } else {
                    RunContext::Interactive
                },
            )
        }
        Work::Scheduled | Work::Resume(WritingRun::Scheduled) => {
            (Approval::default(), RunContext::Unattended)
        }
        Work::Resume(WritingRun::Manual) => (Approval::default(), RunContext::Interactive),
    };
    let outcome = run.execute(
        approval,
        context,
        SystemTime::now(),
        &mut commit,
        &mut control,
        progress,
    );
    if let Some(error) = lease_error.borrow_mut().take() {
        return failed(error);
    }
    match outcome {
        Ok(RunOutcome::Ran(report)) => {
            // A person's sync that ran ends a hold an undo left; one that
            // stopped before running leaves it. A held pair's interrupted
            // sync is never resumed, so `Resume` has none to end.
            if matches!(work, Work::Run(..)) {
                let _ = engine
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .release_automation(id);
            }
            (
                SyncStatus::Finished {
                    result: result(&report),
                },
                None,
            )
                .into()
        }
        Ok(RunOutcome::NeedsApproval(planned)) => (
            SyncStatus::NeedsApproval {
                preview: preview(&planned),
            },
            Some(Reviewed::from(&planned)),
        )
            .into(),
        // Another run kept a folder: the schedule simply tries again.
        Err(error) if error.folder_busy() => Done {
            after: AfterFailure::Retry,
            ..failed(error.to_string())
        },
        Err(error) => failed(error.to_string()),
    }
}

fn preview(preview: &Preview) -> SyncPreview {
    let mut counts = SyncCounts::default();
    let mut items = Vec::new();
    // Reserve up to half the response for changes, even during an error storm.
    let reserved_changes = preview.items().len().min(SYNC_ITEM_LIMIT / 2);
    let failure_limit = preview
        .failures()
        .len()
        .min(SYNC_ITEM_LIMIT - reserved_changes);
    let item_limit = SYNC_ITEM_LIMIT - failure_limit;
    for item in preview.items() {
        let action = action(item.action());
        counts.copy_bytes = counts.copy_bytes.saturating_add(item.bytes());
        match action {
            SyncAction::Copy { .. } => counts.copies += 1,
            SyncAction::Update { .. } => counts.updates += 1,
            SyncAction::Archive { .. } => counts.archives += 1,
            SyncAction::Conflict { .. } => counts.conflicts += 1,
            SyncAction::Blocked => counts.blocked += 1,
            SyncAction::Keep => counts.kept += 1,
            SyncAction::Move { .. } => counts.moves += 1,
        }
        if items.len() < item_limit {
            items.push(wire_item(item));
        }
    }
    let deletions = |side: Side| {
        let counts = preview.deletions(side);
        SyncDeletions {
            deletions: counts.deletions(),
            paths: counts.paths(),
            needs_approval: preview.deletion_review(side, RunContext::Interactive)
                == DeletionReview::ConfirmationRequired,
        }
    };
    SyncPreview {
        items,
        counts,
        left: deletions(Side::Left),
        right: deletions(Side::Right),
        review_token: preview.token().to_string(),
        pair_revision: preview.revision(),
        failures: preview
            .failures()
            .iter()
            .take(failure_limit)
            .map(|failure| SyncFailure {
                path: failure
                    .path()
                    .map_or_else(Vec::new, |path| path.as_bytes().to_vec()),
                message: failure.message().to_owned(),
            })
            .collect(),
        failure_count: preview.failures().len() as u64,
    }
}

fn wire_item(item: &PreviewItem) -> SyncItem {
    let (left, right) = item.versions();
    SyncItem {
        path: item.path().as_bytes().to_vec(),
        action: action(item.action()),
        bytes: item.bytes(),
        moved_from: item.moved_from().map(|path| path.as_bytes().to_vec()),
        left: left.map(|version| version.kind().into()),
        right: right.map(|version| version.kind().into()),
    }
}

fn action(action: Action) -> SyncAction {
    match action {
        Action::Copy {
            to,
            change: ChangeKind::UpdateMetadata,
        } => SyncAction::Update { to: to.into() },
        Action::Copy { to, .. } => SyncAction::Copy { to: to.into() },
        Action::Archive { on } => SyncAction::Archive { on: on.into() },
        Action::Conflict(kind) => SyncAction::Conflict {
            conflict: match kind {
                ConflictKind::BothChanged => SyncConflict::BothChanged,
                ConflictKind::DeletedVersusEdited => SyncConflict::DeletedVersusEdited,
                ConflictKind::TypeMismatch => SyncConflict::TypeMismatch,
                ConflictKind::MetadataOnly => SyncConflict::MetadataOnly,
                ConflictKind::NameClash => SyncConflict::NameClash,
            },
        },
        Action::Blocked => SyncAction::Blocked,
        Action::KeepTarget => SyncAction::Keep,
        Action::Move { on } => SyncAction::Move { on: on.into() },
    }
}

fn result(report: &RunReport) -> SyncResult {
    SyncResult {
        cancelled: report.completion() == Completion::Cancelled,
        copied: report.copied(),
        moved: report.moved(),
        updated: report.updated(),
        archived: report.archived(),
        recovered: report.recovered(),
        conflicts: report.conflicts().len() as u64,
        failures: report
            .failures()
            .iter()
            .take(SYNC_ITEM_LIMIT)
            .map(|failure| SyncFailure {
                path: failure
                    .path()
                    .map_or_else(Vec::new, |path| path.as_bytes().to_vec()),
                message: failure.message().to_owned(),
            })
            .collect(),
        failure_count: report.failures().len() as u64,
        archive: report.archive().to_owned(),
    }
}

fn undone(report: &UndoReport) -> UndoResult {
    UndoResult {
        cancelled: report.completion() == Completion::Cancelled,
        removed: report.removed(),
        restored: report.restored(),
        beside: report.beside(),
        not_undone: report
            .not_undone()
            .iter()
            .take(SYNC_ITEM_LIMIT)
            .map(|failure| SyncFailure {
                path: failure
                    .path()
                    .map_or_else(Vec::new, |path| path.as_bytes().to_vec()),
                message: failure.message().to_owned(),
            })
            .collect(),
        not_undone_count: report.not_undone().len() as u64,
        archive: report.archive().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use foldover_engine::StateLocation;
    use foldover_proto::local::PairMode;

    use super::*;

    fn test_pair() -> SyncPairContext {
        SyncPairContext {
            revision: 1,
            name: "Test pair".into(),
            left_root: b"/left".to_vec(),
            right_root: b"/right".to_vec(),
            mode: PairMode::Sync,
        }
    }

    #[tokio::test]
    async fn a_pair_runs_one_job_at_a_time_and_cancellation_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        let engine =
            Engine::open(&StateLocation::Directory(directory.path().join("state"))).unwrap();
        let engine = Arc::new(Mutex::new(engine));
        let jobs = Arc::new(Jobs::default());
        let id: PairId = "01010101010101010101010101010101".parse().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        jobs.state.lock().unwrap().jobs.insert(
            id,
            Job {
                status: SyncStatus::Working {
                    job: SyncJob::Run,
                    cancelling: false,
                    progress: SyncProgress::default(),
                    pair: test_pair(),
                },
                after: AfterFailure::Review,
                cancel,
                reviewed: None,
                progress: Arc::default(),
            },
        );
        assert_eq!(
            jobs.start(&engine, id, Work::Preview).unwrap_err().code(),
            SYNC_BUSY
        );
        jobs.cancel(id);
        assert_eq!(
            jobs.status(id),
            SyncStatus::Working {
                job: SyncJob::Run,
                cancelling: true,
                progress: SyncProgress::default(),
                pair: test_pair(),
            }
        );
    }

    #[test]
    fn stopping_a_claim_reaches_the_published_job() {
        let jobs = Arc::new(Jobs::default());
        let id: PairId = "01010101010101010101010101010101".parse().unwrap();
        let reservation = jobs.reserve_claim(id, Work::Preview).unwrap();
        let cancel = Arc::clone(&reservation.cancel);

        jobs.cancel(id);
        let claim = reservation.publish(test_pair());
        assert!(cancel.load(Ordering::Relaxed));
        assert!(matches!(
            claim.acknowledged,
            SyncStatus::Working {
                cancelling: true,
                ..
            }
        ));
    }

    #[test]
    fn abandoning_a_stopped_claim_does_not_cancel_its_replacement() {
        let jobs = Arc::new(Jobs::default());
        let id: PairId = "01010101010101010101010101010101".parse().unwrap();
        let reservation = jobs.reserve_claim(id, Work::Preview).unwrap();
        jobs.cancel(id);
        drop(reservation);

        let replacement = jobs.reserve_claim(id, Work::Preview).unwrap();
        let cancel = Arc::clone(&replacement.cancel);
        let claim = replacement.publish(test_pair());
        assert!(!cancel.load(Ordering::Relaxed));
        assert!(matches!(
            claim.acknowledged,
            SyncStatus::Working {
                cancelling: false,
                ..
            }
        ));
    }

    #[test]
    fn progress_waits_for_two_seconds_and_a_completed_copy_before_reporting_speed() {
        let progress = Progress::default();
        assert_eq!(progress.wire(Instant::now()).rate, 0);
        progress.planned(3, 300);
        let start = progress.applying_since.lock().unwrap().unwrap();
        let ready = start + Duration::from_secs(2);
        assert_eq!(progress.wire(ready).rate, 0);
        progress.applied(100);
        let early = progress.wire(ready - Duration::from_nanos(1));
        assert_eq!((early.applied, early.copied), (1, 100));
        assert_eq!(early.rate, 0);
        assert_eq!(progress.wire(ready).rate, 50);
    }

    #[test]
    fn progress_uses_fractional_seconds_for_the_copy_rate() {
        let progress = Progress::default();
        progress.planned(2, u64::MAX);
        let start = progress.applying_since.lock().unwrap().unwrap();
        progress.applied(250);
        assert_eq!(progress.wire(start + Duration::from_millis(2500)).rate, 100);
        progress.applied(u64::MAX - 250);
        assert_eq!(
            progress.wire(start + Duration::from_secs(3)).rate,
            u64::MAX / 3
        );
    }

    async fn settled(jobs: &Jobs, id: PairId) -> SyncStatus {
        for _ in 0..300 {
            let status = jobs.status(id);
            if !matches!(status, SyncStatus::Working { .. }) {
                return status;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("The sync job did not finish")
    }

    fn fixture() -> (tempfile::TempDir, Arc<Mutex<Engine>>, Arc<Jobs>) {
        let directory = tempfile::tempdir().unwrap();
        let engine =
            Engine::open(&StateLocation::Directory(directory.path().join("state"))).unwrap();
        (
            directory,
            Arc::new(Mutex::new(engine)),
            Arc::new(Jobs::default()),
        )
    }

    /// ADR 0054: only automatic syncs follow the effort setting.
    #[test]
    fn only_automatic_syncs_follow_the_effort_setting() {
        let (_directory, engine, _jobs) = fixture();
        let mut engine = engine.lock().unwrap();
        for effort in [Effort::Gentle, Effort::Full] {
            engine.set_automatic_effort(effort).unwrap();
            assert_eq!(Work::Scheduled.effort(&engine), effort);
            for work in [
                Work::Preview,
                Work::Run(Approval::default(), None),
                Work::Undo,
            ] {
                assert_eq!(work.effort(&engine), Effort::Full, "{work:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_panicking_job_fails_and_the_pair_accepts_later_jobs() {
        let (_directory, engine, jobs) = fixture();
        let id: PairId = "01010101010101010101010101010101".parse().unwrap();

        jobs.start_with(id, Work::Preview, test_pair(), || {
            panic!("injected failure")
        })
        .unwrap();
        let status = settled(&jobs, id).await;
        assert!(
            matches!(status, SyncStatus::Failed { .. }),
            "a crash must end Failed, not Working: {status:?}"
        );

        // The panic never touched the engine lock, so a later start still
        // reaches the engine and reports the missing test pair immediately.
        assert_eq!(
            jobs.start(&engine, id, Work::Preview).unwrap_err().code(),
            foldover_proto::local::PAIR_NOT_FOUND
        );
    }

    #[tokio::test]
    async fn a_panic_holding_the_engine_lock_fails_later_jobs_instead_of_hanging() {
        let (_directory, engine, jobs) = fixture();
        let id: PairId = "01010101010101010101010101010101".parse().unwrap();

        let poisoned = Arc::clone(&engine);
        jobs.start_with(id, Work::Preview, test_pair(), move || {
            let _guard = poisoned.lock().unwrap();
            panic!("injected failure")
        })
        .unwrap();
        let status = settled(&jobs, id).await;
        assert!(matches!(status, SyncStatus::Failed { .. }), "{status:?}");

        // The writable engine may be inconsistent, so its poisoned lock is
        // kept: later jobs fail explicitly rather than reuse it or hang.
        assert_eq!(
            jobs.start(&engine, id, Work::Preview).unwrap_err().code(),
            INTERNAL_ERROR
        );
    }
}
