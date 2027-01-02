//! `foldover-service` — service layer. The agent's public API: sessions,
//! `handle` request dispatch, validation and the event bus. Depends on
//! foldover-engine. See PLAN.md §4.4.

mod archive;
mod automation;
#[cfg(test)]
mod deferred_tests;
mod history;
mod peer;
#[cfg(test)]
mod performance_tests;
mod purge;
mod safe_mode;
mod schedule;
mod share;
mod sync;

use std::sync::{Arc, LazyLock, Mutex};

use foldover_engine::{Approval, Engine, ErrorKind, StateLocation};
use foldover_proto::local::{
    ARCHIVE_ITEMS, ARCHIVE_PUT_BACK, ARCHIVE_PUT_BACK_ALL, ARCHIVE_RUNS, AUTOMATION_PAUSE,
    AUTOMATION_RESUME, AUTOMATION_SETTINGS, AUTOMATION_STATUS, HISTORY_LIST, PAIR_REMOVE,
    PEER_CANCEL, PEER_CONFIRM, PEER_PAIR, PEER_PAIRING_CLOSE, PEER_PAIRING_OPEN, PEER_REVOKE,
    PEER_SHARES, PEER_START, PEER_STATUS, PairRevision, SHARE_ADD, SHARE_LIST, SHARE_REMOVE,
};
use foldover_proto::local::{
    AgentCapability, DAEMON_RESUME, DAEMON_STATUS, DaemonStatus, Hello, INTERNAL_ERROR,
    INVALID_PARAMS, METHOD_NOT_FOUND, PAIR_CHECK, PAIR_CREATE, PAIR_GET, PAIR_LIST, PAIR_NOT_FOUND,
    PAIR_PAGE_SIZE, PAIR_PAUSE, PAIR_RESUME, PAIR_UPDATE, PROTOCOL_VERSION, PairCheck, PairInput,
    PairKey, PairList, PairPage, PairRecord, PairUpdate, PairWarning, PairWarnings, ROOT_OVERLAP,
    ROOT_UNAVAILABLE, Request, RpcError, SAFE_MODE, SESSION_HELLO, STALE_REVISION,
    VERSION_MISMATCH,
};
use foldover_proto::local::{
    ConflictKeep, SYNC_CANCEL, SYNC_ITEMS, SYNC_PREVIEW, SYNC_RESOLVE, SYNC_RUN, SYNC_STATUS,
    SYNC_UNDO, SyncItemQuery, SyncKey, SyncResolve, SyncRun,
};
use foldover_proto::local::{
    ENDPOINT_BROWSE, EndpointBrowse, NETWORK_SERVERS, NetworkServer, NetworkServers,
    PEER_UNAVAILABLE, ServerFolderList, ServerFolderRecord,
};
use foldover_types::{PairConfig, PairDraft, PairId, PairRoot, ReviewToken, Side};
use schedule::Scheduler;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use sync::{Jobs, Work};
use tokio::sync::Semaphore;

/// The workspace version reported by health methods and `foldoverd --version`.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The cloneable API façade owns exactly one engine and persistent writer.
/// IPC authenticates private requests before passing them to this handler.
#[derive(Clone)]
pub struct Service {
    engine: Arc<Mutex<Engine>>,
    commands: Arc<Semaphore>,
    jobs: Arc<Jobs>,
    scheduler: Arc<Scheduler>,
    peers: peer::Peers,
    safe_mode: Arc<safe_mode::SafeMode>,
    /// Wakes the task that deletes removed pairs' rows (ADR 0053).
    purge: Arc<purge::Purger>,
    /// Cleared at a clean stop without waiting for the engine, which a
    /// sync may hold for seconds while the system waits to stop us.
    run_marker: foldover_engine::RunMarker,
}

impl Service {
    /// The agent's service over the default state. Its start is recorded,
    /// and a start after a crash loop enters safe mode (PLAN.md §4.2).
    pub fn open() -> Result<Self, foldover_engine::Error> {
        Self::start(
            Engine::open(&StateLocation::Default)?,
            std::time::SystemTime::now(),
        )
    }

    fn start(
        mut engine: Engine,
        now: std::time::SystemTime,
    ) -> Result<Self, foldover_engine::Error> {
        // The service remains available when crash counting fails. Interrupted
        // runs wait for a person when the prior stop cannot be established.
        let (previous_stop, stops) = match engine.note_start(now) {
            Ok(start) => (start.previous_stop, start.unclean_stops),
            Err(error) => {
                eprintln!("foldoverd: unclean stops cannot be counted: {error}");
                (foldover_engine::PreviousStop::Unknown, Vec::new())
            }
        };
        let interrupted = engine.interrupted_at_start(previous_stop)?;
        // Without revisions, a person's interrupted sync waits for them.
        let revisions = match engine.pairs() {
            Ok(pairs) => pairs
                .iter()
                .map(|pair| (pair.id(), pair.revision()))
                .collect(),
            Err(error) => {
                eprintln!("foldoverd: pairs cannot be read; interrupted syncs wait: {error}");
                std::collections::HashMap::new()
            }
        };
        let service = Self::new(engine);
        service.safe_mode.judge(&stops, now);
        service.jobs.load_interrupted(&interrupted, &revisions);
        Ok(service)
    }

    /// Record a clean stop, so the next start does not count this one as
    /// a crash.
    pub fn note_clean_stop(&self) -> Result<(), foldover_engine::Error> {
        Ok(self.run_marker.note_clean_stop()?)
    }

    /// Leave safe mode: the unclean stops behind it are forgotten, and
    /// syncs, scheduled or asked for, run again.
    async fn resume(&self) -> Result<Value, RpcError> {
        let engine = Arc::clone(&self.engine);
        tokio::task::spawn_blocking(move || {
            engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .forget_unclean_stops()
        })
        .await
        .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
        .map_err(engine_error)?;
        self.safe_mode.leave();
        health(Request::call(0, DAEMON_STATUS, None), None).await
    }

    fn new(engine: Engine) -> Self {
        let purge = Arc::default();
        Self {
            run_marker: engine.run_marker(),
            engine: Arc::new(Mutex::new(engine)),
            commands: Arc::new(Semaphore::new(1)),
            jobs: Arc::new(Jobs::with_purger(Arc::clone(&purge))),
            scheduler: Arc::new(Scheduler::new(std::time::Instant::now())),
            peers: Arc::default(),
            safe_mode: Arc::default(),
            purge,
        }
    }

    /// Listen for paired Macs (ADR 0031), if this Mac has any. Otherwise
    /// the first `peer.*` request starts listening.
    pub async fn start_peers(&self) -> Result<(), RpcError> {
        peer::start_if_paired(&self.engine, &self.peers, &self.safe_mode).await
    }

    pub async fn handle(&self, request: Request) -> Result<Value, RpcError> {
        if matches!(request.method(), SESSION_HELLO | DAEMON_STATUS) {
            return health(request, self.safe_mode.active()).await;
        }
        if request.method() == DAEMON_RESUME {
            return self.resume().await;
        }
        if let Some(stops) = self.safe_mode.active()
            && matches!(
                request.method(),
                SYNC_PREVIEW
                    | SYNC_RUN
                    | SYNC_UNDO
                    | SYNC_RESOLVE
                    | ARCHIVE_PUT_BACK
                    | ARCHIVE_PUT_BACK_ALL
            )
        {
            return Err(RpcError::new(
                SAFE_MODE,
                format!(
                    "Syncing is paused: the agent stopped unexpectedly {stops} times in a few \
                     minutes. Resume syncing to try again."
                ),
            ));
        }
        if matches!(
            request.method(),
            SYNC_PREVIEW | SYNC_RUN | SYNC_STATUS | SYNC_CANCEL | SYNC_RESOLVE | SYNC_UNDO
        ) {
            return self.sync(&request).await;
        }
        if request.method() == SYNC_ITEMS {
            let params: SyncItemQuery = parameters(&request)?;
            let id = params
                .id
                .parse::<PairId>()
                .map_err(|error| RpcError::new(INVALID_PARAMS, error.to_string()))?;
            let token = review_token(params.review_token.as_deref())?;
            // Saves and snapshot writes can hold the engine for seconds;
            // wait for it off the runtime so other requests still answer.
            let (engine, jobs) = (Arc::clone(&self.engine), Arc::clone(&self.jobs));
            let page = tokio::task::spawn_blocking(move || {
                jobs.items(&engine, id, token, params.after.as_deref(), params.kind)
            })
            .await
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))??;
            return encode(page);
        }
        if request.method() == NETWORK_SERVERS {
            // Browsing takes about two seconds; wait for it off the runtime.
            let servers = tokio::task::spawn_blocking(foldover_engine::nearby_file_servers)
                .await
                .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
                .map_err(|error| RpcError::new(PEER_UNAVAILABLE, error.to_string()))?;
            return encode(NetworkServers {
                servers: servers
                    .into_iter()
                    .map(|server| NetworkServer {
                        name: server.name,
                        host: server.host,
                        port: server.port,
                    })
                    .collect(),
            });
        }
        if request.method() == ENDPOINT_BROWSE {
            return browse(parameters(&request)?).await;
        }
        if matches!(
            request.method(),
            ARCHIVE_RUNS | ARCHIVE_ITEMS | ARCHIVE_PUT_BACK | ARCHIVE_PUT_BACK_ALL
        ) {
            return archive::handle(&self.engine, &self.jobs, &request).await;
        }
        if matches!(
            request.method(),
            AUTOMATION_STATUS | AUTOMATION_PAUSE | AUTOMATION_RESUME | AUTOMATION_SETTINGS
        ) {
            return automation::handle(&self.engine, &request).await;
        }
        if matches!(
            request.method(),
            PEER_STATUS
                | PEER_START
                | PEER_PAIRING_OPEN
                | PEER_PAIRING_CLOSE
                | PEER_PAIR
                | PEER_CONFIRM
                | PEER_CANCEL
                | PEER_REVOKE
                | PEER_SHARES
        ) {
            return peer::handle(&self.engine, &self.peers, &self.safe_mode, &request).await;
        }
        if matches!(request.method(), SHARE_LIST | SHARE_ADD | SHARE_REMOVE) {
            return share::handle(&self.engine, &request).await;
        }
        if request.method() == HISTORY_LIST {
            return history::handle(&self.engine, &request).await;
        }
        let command = Command::parse(&request)?;
        let removes = matches!(command, Command::Remove { .. });
        let permit = Arc::clone(&self.commands)
            .acquire_owned()
            .await
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "Configuration worker is unavailable"))?;
        let engine = Arc::clone(&self.engine);
        let jobs = Arc::clone(&self.jobs);
        let answer = tokio::task::spawn_blocking(move || {
            // Retain ownership even if a client disconnects while its command commits.
            let _permit = permit;
            // The reservation and the busy check are one lock acquisition,
            // so a job cannot start in between; the guard outlives the
            // write below. The jobs lock itself is never held across the
            // engine lock, keeping the two lock orders disjoint.
            let _mutation = if let Some(id) = command.mutation_target() {
                let mutation = match command {
                    Command::Update { .. } => jobs.editing(id)?,
                    _ => jobs.mutation(id)?,
                };
                #[cfg(test)]
                jobs.wait_mutation_gate();
                Some(mutation)
            } else {
                None
            };
            let mut engine = engine
                .lock()
                .map_err(|_| RpcError::new(INTERNAL_ERROR, "Configuration worker failed"))?;
            command.execute(&mut engine, &jobs)
        })
        .await
        .map_err(|_| RpcError::new(INTERNAL_ERROR, "Configuration worker failed"))?;
        if removes && answer.is_ok() {
            self.purge.wake();
        }
        answer
    }
}

impl Service {
    /// Sync jobs bypass the configuration queue: they hold the engine only to
    /// read inputs and commit progress.
    async fn sync(&self, request: &Request) -> Result<Value, RpcError> {
        let pair = |id: &str| {
            id.parse::<PairId>()
                .map_err(|error| RpcError::new(INVALID_PARAMS, error.to_string()))
        };
        let status = match request.method() {
            SYNC_RESOLVE => {
                let params: SyncResolve = parameters(request)?;
                let id = pair(&params.id)?;
                let path = foldover_types::SyncPath::try_from(params.path)
                    .map_err(|error| RpcError::new(INVALID_PARAMS, error.to_string()))?;
                let token = review_token(params.review_token.as_deref())?;
                let (jobs, engine) = (Arc::clone(&self.jobs), Arc::clone(&self.engine));
                // Resolutions record to the engine and keep-both copies
                // files; keep them off the runtime.
                tokio::task::spawn_blocking(move || match params.keep {
                    ConflictKeep::Left => jobs.resolve(&engine, id, &path, Side::Left, token),
                    ConflictKeep::Right => jobs.resolve(&engine, id, &path, Side::Right, token),
                    ConflictKeep::Both => jobs.keep_both(&engine, id, &path, token),
                    ConflictKeep::Skip => jobs.skip(&engine, id, &path, token),
                })
                .await
                .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))??;
                return encode(self.jobs.status(id));
            }
            SYNC_RUN => {
                let params: SyncRun = parameters(request)?;
                let token = review_token(params.review_token.as_deref())?;
                let approval = Approval::new(
                    params.approved_left_deletions,
                    params.approved_right_deletions,
                );
                self.start_job(pair(&params.id)?, Work::Run(approval, token))
                    .await?
            }
            method => {
                let id = pair(&parameters::<SyncKey>(request)?.id)?;
                match method {
                    SYNC_PREVIEW => self.start_job(id, Work::Preview).await?,
                    SYNC_UNDO => self.start_job(id, Work::Undo).await?,
                    SYNC_CANCEL => {
                        self.cancel(id).await?;
                        self.jobs.status(id)
                    }
                    _ => self.jobs.status(id),
                }
            }
        };
        encode(status)
    }

    /// Stop the pair's job, or decline its interrupted run so nothing
    /// continues it (ADR 0055). A job that started meanwhile is stopped.
    async fn cancel(&self, id: PairId) -> Result<(), RpcError> {
        if !self.jobs.is_interrupted(id) {
            self.jobs.cancel(id);
            return Ok(());
        }
        let engine = Arc::clone(&self.engine);
        tokio::task::spawn_blocking(move || {
            engine
                .lock()
                .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
                .forget_interrupted(id)
                .map_err(engine_error)
        })
        .await
        .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))??;
        if !self.jobs.clear_interrupted(id) {
            self.jobs.cancel(id);
        }
        Ok(())
    }

    async fn start_job(
        &self,
        id: PairId,
        work: Work,
    ) -> Result<foldover_proto::local::SyncStatus, RpcError> {
        let (jobs, engine) = (Arc::clone(&self.jobs), Arc::clone(&self.engine));
        // Job claims activate saved settings under the engine lock. Wait
        // off the runtime so cancellation and status remain responsive.
        tokio::task::spawn_blocking(move || jobs.start(&engine, id, work))
            .await
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
    }
}

enum Command {
    List(Option<PairId>),
    Get(PairId),
    Create(PairDraft),
    /// Readiness warnings for a draft that has not been saved (PLAN.md
    /// §3.6); touches disks like creation but mutates nothing. `editing`
    /// is the pair the draft would replace.
    Check {
        configuration: PairDraft,
        editing: Option<PairId>,
    },
    Update {
        id: PairId,
        revision: u64,
        configuration: PairDraft,
    },
    Remove {
        id: PairId,
        revision: u64,
    },
    /// Hold the pair's automatic syncs until resumed; a running job and
    /// manual syncs go on, so no reservation is needed.
    Pause(PairId),
    Resume(PairId),
}

impl Command {
    fn parse(request: &Request) -> Result<Self, RpcError> {
        let invalid =
            |error: foldover_types::InvalidPair| RpcError::new(INVALID_PARAMS, error.to_string());
        match request.method() {
            PAIR_LIST => {
                let params: PairList = parameters(request)?;
                Ok(Self::List(
                    params
                        .after
                        .map(|id| id.parse())
                        .transpose()
                        .map_err(invalid)?,
                ))
            }
            PAIR_GET => {
                let params: PairKey = parameters(request)?;
                Ok(Self::Get(params.id.parse().map_err(invalid)?))
            }
            PAIR_CREATE => {
                let params: PairInput = parameters(request)?;
                Ok(Self::Create(params.try_into().map_err(invalid)?))
            }
            PAIR_CHECK => {
                let params: PairCheck = parameters(request)?;
                Ok(Self::Check {
                    configuration: params.configuration.try_into().map_err(invalid)?,
                    editing: params
                        .id
                        .map(|id| id.parse())
                        .transpose()
                        .map_err(invalid)?,
                })
            }
            PAIR_UPDATE => {
                let params: PairUpdate = parameters(request)?;
                Ok(Self::Update {
                    id: params.id.parse().map_err(invalid)?,
                    revision: expected_revision(params.revision)?,
                    configuration: params.configuration.try_into().map_err(invalid)?,
                })
            }
            PAIR_REMOVE => {
                let params: PairRevision = parameters(request)?;
                Ok(Self::Remove {
                    id: params.id.parse().map_err(invalid)?,
                    revision: expected_revision(params.revision)?,
                })
            }
            PAIR_PAUSE | PAIR_RESUME => {
                let params: PairKey = parameters(request)?;
                let id = params.id.parse().map_err(invalid)?;
                Ok(if request.method() == PAIR_PAUSE {
                    Self::Pause(id)
                } else {
                    Self::Resume(id)
                })
            }
            _ => Err(RpcError::new(METHOD_NOT_FOUND, "Method not found")),
        }
    }

    /// The existing pair whose configuration this command replaces.
    fn mutation_target(&self) -> Option<PairId> {
        match self {
            Self::Update { id, .. } | Self::Remove { id, .. } => Some(*id),
            Self::List(_)
            | Self::Get(_)
            | Self::Create(_)
            | Self::Check { .. }
            | Self::Pause(_)
            | Self::Resume(_) => None,
        }
    }

    fn execute(self, engine: &mut Engine, jobs: &Jobs) -> Result<Value, RpcError> {
        match self {
            Self::List(after) => {
                let mut pairs = engine
                    .pairs_after(after, PAIR_PAGE_SIZE + 1)
                    .map_err(engine_error)?;
                let next = if pairs.len() > PAIR_PAGE_SIZE {
                    pairs.pop();
                    pairs.last().map(|pair| pair.id().to_string())
                } else {
                    None
                };
                let paused = engine.paused_pairs().map_err(engine_error)?;
                encode(PairPage {
                    pairs: pairs
                        .iter()
                        .map(|pair| PairRecord {
                            paused: paused.contains(&pair.id()),
                            ..PairRecord::from(pair)
                        })
                        .collect(),
                    next,
                })
            }
            Self::Get(id) => encode(record(engine, &engine.pair(id).map_err(engine_error)?)?),
            Self::Create(draft) => encode(PairRecord::from(
                &engine.create_pair(&draft).map_err(engine_error)?,
            )),
            Self::Check {
                configuration,
                editing,
            } => {
                let warnings = engine
                    .check_pair(&configuration, editing)
                    .map_err(engine_error)?;
                encode(PairWarnings {
                    warnings: warnings.into_iter().map(readiness_warning).collect(),
                })
            }
            Self::Update {
                id,
                revision,
                configuration,
            } => {
                let saved = if jobs.is_working(id) {
                    engine.defer_pair_update(id, revision, &configuration)
                } else {
                    engine.update_pair(id, revision, &configuration)
                }
                .map_err(engine_error)?;
                encode(record(engine, &saved)?)
            }
            Self::Remove { id, revision } => encode(PairRecord::from(
                &engine.remove_pair(id, revision).map_err(engine_error)?,
            )),
            Self::Pause(id) => {
                engine.pause_pair(id).map_err(engine_error)?;
                encode(record(engine, &engine.pair(id).map_err(engine_error)?)?)
            }
            Self::Resume(id) => {
                engine.resume_pair(id).map_err(engine_error)?;
                encode(record(engine, &engine.pair(id).map_err(engine_error)?)?)
            }
        }
    }
}

/// The wire record of `pair`, with whether a person paused it.
fn record(engine: &Engine, pair: &PairConfig) -> Result<PairRecord, RpcError> {
    Ok(PairRecord {
        paused: engine
            .paused_pairs()
            .map_err(engine_error)?
            .contains(&pair.id()),
        ..PairRecord::from(pair)
    })
}

/// The wire form of an engine readiness warning; English wording lives
/// in the app, which knows its folders' display names.
fn readiness_warning(warning: foldover_engine::ReadinessWarning) -> PairWarning {
    use foldover_engine::ReadinessWarning as Warning;
    match warning {
        Warning::CloudManaged { side, provider } => PairWarning::CloudManaged {
            side: side.into(),
            provider: provider.name().to_owned(),
        },
        Warning::MetadataUnsupported { side } => {
            PairWarning::MetadataUnsupported { side: side.into() }
        }
        Warning::NamesDiffer { side } => PairWarning::NamesDiffer { side: side.into() },
        Warning::RecordsUnsupported { side } => {
            PairWarning::RecordsUnsupported { side: side.into() }
        }
        Warning::Overlap { side, name, .. } => PairWarning::Overlap {
            side: side.into(),
            pair_name: name,
        },
        Warning::Unverified { side, name, .. } => PairWarning::Unverified {
            side: side.into(),
            pair_name: name,
        },
    }
}

pub(crate) fn expected_revision(revision: u64) -> Result<u64, RpcError> {
    if revision == 0 || revision > i64::MAX as u64 {
        return Err(RpcError::new(
            INVALID_PARAMS,
            foldover_types::InvalidPair::Revision.to_string(),
        ));
    }
    Ok(revision)
}

/// Parse a presented review token; a malformed one is a parameter error
/// before any job or engine work, while `None` is handled by the callee.
fn review_token(value: Option<&str>) -> Result<Option<ReviewToken>, RpcError> {
    value
        .map(|token| token.parse::<ReviewToken>())
        .transpose()
        .map_err(|error| RpcError::new(INVALID_PARAMS, error.to_string()))
}

fn parameters<T: DeserializeOwned>(request: &Request) -> Result<T, RpcError> {
    serde_json::from_value(
        request
            .params()
            .cloned()
            .unwrap_or_else(|| serde_json::json!({})),
    )
    .map_err(|_| RpcError::new(INVALID_PARAMS, "Invalid method parameters"))
}

/// Server browses in flight at once, per root; a timed-out browse
/// keeps running on the blocking pool, so few enough that a pile of
/// them cannot crowd other blocking calls out — and scoped by root so
/// one black-holed server cannot starve browsing the others.
static BROWSES: LazyLock<Mutex<std::collections::HashMap<Vec<u8>, Arc<tokio::sync::Semaphore>>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// Browses at once against one root; the map's reaping keeps a slot
/// while any of this many permits is still out.
const MAX_BROWSES_PER_ROOT: usize = 4;

/// The folders in a folder on an SFTP server. Connecting can take
/// seconds, so it waits off the runtime; it never touches the engine's
/// state, so other requests go on.
async fn browse(params: EndpointBrowse) -> Result<Value, RpcError> {
    let PairRoot::Sftp(root) = PairRoot::from_bytes(params.root.clone())
        .map_err(|error| RpcError::new(INVALID_PARAMS, error.to_string()))?
    else {
        return Err(RpcError::new(
            INVALID_PARAMS,
            "Only folders on SFTP servers are browsed",
        ));
    };
    // Only validated roots get a slot, but parsing does not bound the
    // map: any distinct sftp:// root passes, so drop the slots no
    // in-flight browse is holding before adding one, and refuse while
    // that many are still going.
    const MAX_ROOTS: usize = 256;
    let browses = {
        let mut browses_by_root = BROWSES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = browses_by_root.get(&params.root) {
            slot.clone()
        } else {
            if browses_by_root.len() >= MAX_ROOTS {
                // A permit an abandoned browse still holds pins its
                // semaphore; reaping would mint four fresh permits for
                // the same black-holed root on the next browse.
                browses_by_root.retain(|_, slot| {
                    Arc::strong_count(slot) > 1 || slot.available_permits() < MAX_BROWSES_PER_ROOT
                });
                if browses_by_root.len() >= MAX_ROOTS {
                    return Err(RpcError::new(
                        INTERNAL_ERROR,
                        "Too many servers are being browsed",
                    ));
                }
            }
            let slot = Arc::new(tokio::sync::Semaphore::new(MAX_BROWSES_PER_ROOT));
            browses_by_root.insert(params.root, slot.clone());
            slot
        }
    };
    // Waiting for a slot is bounded on its own: queue time behind a
    // busy root is not the browse's, and the error says which ran out.
    let permit = tokio::time::timeout(std::time::Duration::from_secs(30), browses.acquire_owned())
        .await
        .map_err(|_| RpcError::new(INTERNAL_ERROR, "Waiting for a browse slot timed out"))?
        .expect("a browses semaphore is never closed");
    // The engine bounds each phase, but a black-holed server can still
    // outwait a person's patience; bound the wait too. The task itself
    // cannot be cancelled once it is on the blocking pool, so it also
    // holds a permit: abandoned browses pile up no deeper than BROWSES.
    let folder = tokio::time::timeout(std::time::Duration::from_secs(120), async move {
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            foldover_engine::browse_server(&root)
        })
        .await
    })
    .await
    .map_err(|_| RpcError::new(INTERNAL_ERROR, "Browsing the server timed out"))?
    .map_err(|_| RpcError::new(INTERNAL_ERROR, "The sync engine failed"))?
    .map_err(engine_error)?;
    encode(ServerFolderList {
        root: folder.root.as_bytes().to_vec(),
        parent: folder.parent.map(|parent| parent.as_bytes().to_vec()),
        folders: folder
            .folders
            .into_iter()
            .map(|(name, root)| ServerFolderRecord {
                name,
                root: root.as_bytes().to_vec(),
            })
            .collect(),
    })
}

fn encode(value: impl Serialize) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|_| RpcError::new(INTERNAL_ERROR, "Cannot encode response"))
}

pub(crate) fn engine_error(error: foldover_engine::Error) -> RpcError {
    let code = match error.kind() {
        ErrorKind::Storage => INTERNAL_ERROR,
        ErrorKind::NotFound => PAIR_NOT_FOUND,
        ErrorKind::Changed => STALE_REVISION,
        ErrorKind::Unavailable => ROOT_UNAVAILABLE,
        ErrorKind::Overlap => ROOT_OVERLAP,
        ErrorKind::Invalid => INVALID_PARAMS,
    };
    RpcError::new(code, error.to_string())
}

async fn health(request: Request, safe_mode: Option<u32>) -> Result<Value, RpcError> {
    match request.method() {
        SESSION_HELLO => {
            let protocol = request
                .params()
                .and_then(Value::as_object)
                .and_then(|params| params.get("protocol_version"))
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    RpcError::new(INVALID_PARAMS, "session.hello needs protocol_version")
                })?;
            if protocol != u64::from(PROTOCOL_VERSION) {
                return Err(RpcError::new(
                    VERSION_MISMATCH,
                    "Unsupported agent protocol version",
                ));
            }
            serde_json::to_value(Hello {
                protocol_version: PROTOCOL_VERSION,
                core_version: version().to_owned(),
            })
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "Cannot encode hello"))
        }
        DAEMON_STATUS => {
            if request.params().is_some_and(|params| {
                !matches!(params, Value::Object(object) if object.is_empty())
                    && !matches!(params, Value::Array(array) if array.is_empty())
            }) {
                return Err(RpcError::new(
                    INVALID_PARAMS,
                    "daemon.status takes no parameters",
                ));
            }
            serde_json::to_value(DaemonStatus {
                core_version: version().to_owned(),
                capability: AgentCapability::Sync,
                safe_mode: safe_mode
                    .map(|unclean_stops| foldover_proto::local::SafeMode { unclean_stops }),
            })
            .map_err(|_| RpcError::new(INTERNAL_ERROR, "Cannot encode status"))
        }
        _ => Err(RpcError::new(METHOD_NOT_FOUND, "Method not found")),
    }
}

#[cfg(test)]
mod tests {
    use foldover_engine::PreviousStop::{Clean, Unclean};

    use super::*;
    use foldover_engine::{
        Completion, Environment, MountSources, NetworkCost, PowerMode, local_time,
    };
    use foldover_proto::local::{
        SyncCounts, SyncDeletions, SyncJob, SyncPreview, SyncResult, SyncStatus,
    };
    use foldover_proto::local::{SyncPairContext, SyncProgress, UndoResult};
    use foldover_types::LocalDateTime;
    use serde_json::json;
    use std::{fs, os::unix::ffi::OsStrExt, path::Path, time::SystemTime};

    fn fixture() -> (tempfile::TempDir, Service) {
        let directory = tempfile::tempdir().unwrap();
        let engine =
            Engine::open(&StateLocation::Directory(directory.path().join("state"))).unwrap();
        (directory, Service::new(engine))
    }

    fn pair_context(service: &Service, id: PairId) -> SyncPairContext {
        let pair = service.engine.lock().unwrap().active_pair(id).unwrap();
        SyncPairContext::from(&pair)
    }

    fn input(directory: &Path, name: &str) -> Value {
        let left = directory.join(format!("{name}-left"));
        let right = directory.join(format!("{name}-right"));
        fs::create_dir(&left).unwrap();
        fs::create_dir(&right).unwrap();
        json!({"name":name, "left_root":left.as_os_str().as_bytes(), "right_root":right.as_os_str().as_bytes(), "mode":{"kind":"sync"}, "options":{"modification_times":"sync","extended_attributes":"sync","permissions":"ignore","durability":"standard","schedule":{"kind":"manual"},"filters":[]}})
    }

    #[tokio::test]
    async fn concurrent_creation_is_serialized_and_updates_require_the_current_revision() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Photos");
        let (first, second) = tokio::join!(
            service.handle(Request::call(1, PAIR_CREATE, Some(input.clone()))),
            service.handle(Request::call(2, PAIR_CREATE, Some(input.clone())))
        );
        let (Ok(created), Err(rejected)) = (if first.is_ok() {
            (first, second)
        } else {
            (second, first)
        }) else {
            panic!("Exactly one reservation must succeed");
        };
        assert_eq!(rejected.code(), ROOT_OVERLAP);
        let id = created["id"].clone();
        let mut updated = input.clone();
        updated["name"] = json!("Renamed");
        let params = json!({"id":id, "revision":created["revision"], "configuration":updated});
        let saved = service
            .handle(Request::call(3, PAIR_UPDATE, Some(params.clone())))
            .await
            .unwrap();
        assert_eq!(saved["revision"], 2);
        assert_eq!(saved["configuration"]["name"], "Renamed");
        assert_eq!(
            service
                .handle(Request::call(4, PAIR_UPDATE, Some(params)))
                .await
                .unwrap_err()
                .code(),
            STALE_REVISION
        );
        assert_eq!(
            service
                .handle(Request::call(5, PAIR_GET, Some(json!({"id":id}))))
                .await
                .unwrap(),
            saved
        );
        let page = service
            .handle(Request::call(6, PAIR_LIST, None))
            .await
            .unwrap();
        assert_eq!(page["pairs"], json!([saved]));
        assert!(page["next"].is_null());
    }

    #[tokio::test]
    async fn pair_check_warns_without_saving_and_never_blocks() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Photos");
        let check = |configuration: &Value| json!({ "configuration": configuration });
        let checked = service
            .handle(Request::call(1, PAIR_CHECK, Some(check(&input))))
            .await
            .unwrap();
        // Ordinary local folders warn about nothing on CI's filesystems.
        assert_eq!(checked, json!({"warnings":[]}));
        // A root that will not open earns no warnings: saving reports it.
        let mut missing = input.clone();
        missing["left_root"] = json!(directory.path().join("missing").as_os_str().as_bytes());
        let checked = service
            .handle(Request::call(2, PAIR_CHECK, Some(check(&missing))))
            .await
            .unwrap();
        assert_eq!(checked, json!({"warnings":[]}));
        // Checking saves nothing.
        let page = service
            .handle(Request::call(3, PAIR_LIST, None))
            .await
            .unwrap();
        assert_eq!(page["pairs"], json!([]));
        // It validates like creation.
        let mut unknown_field = input.clone();
        unknown_field["run_now"] = json!(true);
        assert_eq!(
            service
                .handle(Request::call(4, PAIR_CHECK, Some(check(&unknown_field))))
                .await
                .unwrap_err()
                .code(),
            INVALID_PARAMS
        );

        // Folders another pair writes are named, so the editor can say
        // which pair before saving refuses them; the edited pair is not.
        let saved = service
            .handle(Request::call(5, PAIR_CREATE, Some(input.clone())))
            .await
            .unwrap();
        let checked = service
            .handle(Request::call(6, PAIR_CHECK, Some(check(&input))))
            .await
            .unwrap();
        assert_eq!(
            checked,
            json!({"warnings":[
                {"kind":"overlap","side":"left","pairName":"Photos"},
                {"kind":"overlap","side":"right","pairName":"Photos"},
            ]})
        );
        let editing = json!({ "id": saved["id"], "configuration": input });
        let checked = service
            .handle(Request::call(7, PAIR_CHECK, Some(editing)))
            .await
            .unwrap();
        assert_eq!(checked, json!({"warnings":[]}));
    }

    #[tokio::test]
    async fn malformed_private_parameters_never_mutate_the_catalog() {
        let (directory, service) = fixture();
        let valid = input(directory.path(), "Photos");
        let mut unknown_field = valid.clone();
        unknown_field["run_now"] = json!(true);
        let mut relative_root = valid.clone();
        relative_root["left_root"] = json!([b'a']);
        for params in [json!({}), json!(null), unknown_field, relative_root] {
            assert_eq!(
                service
                    .handle(Request::call(1, PAIR_CREATE, Some(params)))
                    .await
                    .unwrap_err()
                    .code(),
                INVALID_PARAMS
            );
        }
        for (method, params) in [
            (PAIR_LIST, json!({"after":"invalid"})),
            (PAIR_GET, json!({"id":"invalid"})),
            (
                PAIR_UPDATE,
                json!({"id":"01010101010101010101010101010101", "revision":0, "configuration":valid}),
            ),
        ] {
            assert_eq!(
                service
                    .handle(Request::call(1, method, Some(params)))
                    .await
                    .unwrap_err()
                    .code(),
                INVALID_PARAMS
            );
        }
        assert_eq!(
            service
                .handle(Request::call(
                    1,
                    PAIR_GET,
                    Some(json!({"id":"01010101010101010101010101010101"}))
                ))
                .await
                .unwrap_err()
                .code(),
            PAIR_NOT_FOUND
        );
        assert_eq!(
            service
                .handle(Request::call(1, "run.start", None))
                .await
                .unwrap_err()
                .code(),
            METHOD_NOT_FOUND
        );
        assert!(
            service
                .handle(Request::call(1, PAIR_LIST, None))
                .await
                .unwrap()["pairs"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn catalog_pages_have_stable_identity_order_and_no_duplicates() {
        let (directory, service) = fixture();
        let count = PAIR_PAGE_SIZE + 2;
        for index in 0..count {
            service
                .handle(Request::call(
                    1,
                    PAIR_CREATE,
                    Some(input(directory.path(), &format!("Pair {index}"))),
                ))
                .await
                .unwrap();
        }
        let first = service
            .handle(Request::call(1, PAIR_LIST, None))
            .await
            .unwrap();
        assert_eq!(first["pairs"].as_array().unwrap().len(), PAIR_PAGE_SIZE);
        let second = service
            .handle(Request::call(
                1,
                PAIR_LIST,
                Some(json!({"after":first["next"]})),
            ))
            .await
            .unwrap();
        assert!(second["next"].is_null());
        let ids: Vec<_> = first["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .chain(second["pairs"].as_array().unwrap())
            .map(|pair| pair["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), count);
        assert!(ids.windows(2).all(|ids| ids[0] < ids[1]));
    }

    #[tokio::test]
    async fn removal_is_scoped_to_the_validated_pair_revision() {
        let (directory, service) = fixture();
        let pair = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Photos")),
            ))
            .await
            .unwrap();
        for params in [
            json!({"id":pair["id"], "revision":0}),
            json!({"id":pair["id"], "revision":1, "root":"/elsewhere"}),
        ] {
            assert_eq!(
                service
                    .handle(Request::call(1, PAIR_REMOVE, Some(params)))
                    .await
                    .unwrap_err()
                    .code(),
                INVALID_PARAMS
            );
        }
        assert_eq!(
            service
                .handle(Request::call(
                    1,
                    PAIR_REMOVE,
                    Some(json!({"id":pair["id"], "revision":2}))
                ))
                .await
                .unwrap_err()
                .code(),
            STALE_REVISION
        );
        assert_eq!(
            service
                .handle(Request::call(1, PAIR_GET, Some(json!({"id":pair["id"]}))))
                .await
                .unwrap(),
            pair
        );
        assert_eq!(
            service
                .handle(Request::call(
                    1,
                    PAIR_REMOVE,
                    Some(json!({"id":pair["id"], "revision":1}))
                ))
                .await
                .unwrap(),
            pair
        );
        assert_eq!(
            service
                .handle(Request::call(
                    1,
                    PAIR_REMOVE,
                    Some(json!({"id":pair["id"], "revision":1}))
                ))
                .await
                .unwrap_err()
                .code(),
            PAIR_NOT_FOUND
        );
    }

    #[tokio::test]
    async fn health_dispatch_validates_parameters_and_has_no_private_state() {
        let status = health(Request::call(1, DAEMON_STATUS, None), None)
            .await
            .unwrap();
        let status: DaemonStatus = serde_json::from_value(status).unwrap();
        assert_eq!(status.capability, AgentCapability::Sync);
        assert_eq!(status.core_version, version());
        assert_eq!(
            health(Request::call(1, "pair.list", None), None)
                .await
                .unwrap_err()
                .code(),
            METHOD_NOT_FOUND
        );
        assert_eq!(
            health(
                Request::call(1, DAEMON_STATUS, Some(json!({"root":"private"}))),
                None
            )
            .await
            .unwrap_err()
            .code(),
            INVALID_PARAMS
        );
        assert_eq!(
            health(Request::call(1, SESSION_HELLO, None), None)
                .await
                .unwrap_err()
                .code(),
            INVALID_PARAMS
        );
        assert_eq!(
            health(
                Request::call(
                    1,
                    SESSION_HELLO,
                    Some(json!({"protocol_version": PROTOCOL_VERSION + 1}))
                ),
                None
            )
            .await
            .unwrap_err()
            .code(),
            VERSION_MISMATCH
        );
        let hello = health(
            Request::call(
                1,
                SESSION_HELLO,
                Some(json!({"protocol_version": PROTOCOL_VERSION})),
            ),
            None,
        )
        .await
        .unwrap();
        assert_eq!(hello["core_version"], version());
    }

    /// PLAN.md §4.2: in a crash loop the agent syncs nothing, says so in
    /// its status, and syncs again once a person resumes.
    #[tokio::test]
    async fn safe_mode_reports_itself_refuses_syncs_and_resumes() {
        let (_directory, service) = fixture();
        let at = |seconds| std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let stops = {
            let engine = service.engine.lock().unwrap();
            engine.note_start(at(1)).unwrap();
            engine.note_start(at(2)).unwrap();
            engine.note_start(at(3)).unwrap();
            engine.note_start(at(4)).unwrap().unclean_stops
        };
        service.safe_mode.judge(&stops, at(4));

        let status = |service: &Service| {
            let service = service.clone();
            async move {
                let status = service
                    .handle(Request::call(1, DAEMON_STATUS, None))
                    .await
                    .unwrap();
                serde_json::from_value::<DaemonStatus>(status).unwrap()
            }
        };
        assert_eq!(
            status(&service).await.safe_mode,
            Some(foldover_proto::local::SafeMode { unclean_stops: 3 })
        );
        for method in [SYNC_RUN, SYNC_PREVIEW, SYNC_UNDO, ARCHIVE_PUT_BACK] {
            let refused = service.handle(Request::call(1, method, None)).await;
            assert_eq!(refused.unwrap_err().code(), SAFE_MODE, "{method}");
        }
        assert!(service.run_due(std::time::Instant::now()).is_empty());

        service
            .handle(Request::call(1, DAEMON_RESUME, None))
            .await
            .unwrap();
        assert_eq!(status(&service).await.safe_mode, None);
        // The stops behind it are forgotten.
        let engine = service.engine.lock().unwrap();
        assert_eq!(engine.note_start(at(5)).unwrap().unclean_stops, [at(5)]);
    }

    #[tokio::test]
    async fn network_servers_lists_what_the_network_shows() {
        // Live multicast on this host; set FOLDOVER_MDNS_TESTS=1 to run it.
        if std::env::var_os("FOLDOVER_MDNS_TESTS").is_none() {
            return;
        }
        let (_directory, service) = fixture();
        // Browsing waits about two seconds, and an empty list is the
        // ordinary answer on a CI network.
        let listed = service
            .handle(Request::call(1, NETWORK_SERVERS, None))
            .await
            .unwrap();
        assert!(listed["servers"].is_array(), "{listed}");
    }

    #[tokio::test]
    async fn browsing_takes_only_folders_on_servers() {
        let (_directory, service) = fixture();
        for params in [
            json!({"root": b"/Users/alice".to_vec()}),
            json!({"root": b"sftp://nas".to_vec()}),
            json!({"path": "/"}),
        ] {
            let refused = service
                .handle(Request::call(1, ENDPOINT_BROWSE, Some(params)))
                .await
                .unwrap_err();
            assert_eq!(refused.code(), INVALID_PARAMS);
        }
    }

    #[test]
    fn version_is_the_package_version() {
        assert_eq!(super::version(), env!("CARGO_PKG_VERSION"));
        assert!(!super::version().is_empty());
    }

    async fn settled(service: &Service, key: &Value) -> Value {
        // Generous: runs wait out the racy-timestamp window on slow hosts.
        settle(service, key, 3_000).await
    }

    /// Runs that copy or archive dozens of entries take longer to finish.
    async fn settled_slow(service: &Service, key: &Value) -> Value {
        settle(service, key, 10_000).await
    }

    async fn settle(service: &Service, key: &Value, polls: usize) -> Value {
        for _ in 0..polls {
            let status = service
                .handle(Request::call(9, SYNC_STATUS, Some(key.clone())))
                .await
                .unwrap();
            if status["state"] != "working" {
                return status;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("The sync job did not finish");
    }

    /// Wait for every readiness probe the last tick dispatched.
    async fn probes_idle(service: &Service) {
        for _ in 0..3_000 {
            if service.scheduler.probes_settled() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("A readiness probe did not finish");
    }

    async fn caught_up(service: &Service) {
        for _ in 0..3_000 {
            if service.scheduler.caught_up() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("A start-up replay did not finish");
    }

    /// Tick, wait for the probes it dispatched, and tick again so their
    /// results can start runs; returns every pair started.
    async fn run_due_started(service: &Service, at: std::time::Instant) -> Vec<PairId> {
        let mut started = service.run_due(at);
        probes_idle(service).await;
        started.extend(service.run_due(at));
        started
    }

    /// Start a batch with the local wall clock injected.
    async fn run_due_started_at(
        service: &Service,
        at: std::time::Instant,
        local: Option<LocalDateTime>,
    ) -> Vec<PairId> {
        let started = service.run_due_at(at, Environment::now(), local);
        // The worker records real wall-clock time, not the injected future.
        // Once it starts, another synthetic tick could start it twice if
        // the first job already finished while this helper awaited probes.
        if !started.is_empty() {
            return started;
        }
        probes_idle(service).await;
        service.run_due_at(at, Environment::now(), local)
    }

    /// `run_due_started` with the environment injected.
    async fn run_due_started_in(
        service: &Service,
        at: std::time::Instant,
        environment: Environment,
    ) -> Vec<PairId> {
        let mut started = service.run_due_in(at, environment);
        probes_idle(service).await;
        started.extend(service.run_due_in(at, environment));
        started
    }

    /// A pair's first run must be reviewed by a person (PLAN.md §3.2):
    /// preview it, then run that plan back with its token. Returns the
    /// run's settled status.
    async fn first_sync(service: &Service, key: &Value) -> Value {
        first_run(service, key, 3_000).await
    }

    /// `first_sync` for plans that copy or archive dozens of entries.
    async fn first_sync_slow(service: &Service, key: &Value) -> Value {
        first_run(service, key, 10_000).await
    }

    async fn first_run(service: &Service, key: &Value, polls: usize) -> Value {
        service
            .handle(Request::call(8, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settle(service, key, polls).await;
        let run = json!({"id": key["id"], "approved_left_deletions": 0, "approved_right_deletions": 0, "review_token": previewed["preview"]["review_token"]});
        service
            .handle(Request::call(9, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        settle(service, key, polls).await
    }

    #[tokio::test]
    async fn an_automatic_backup_runs_on_its_first_scheduled_tick() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "FirstScheduled");
        input["mode"] = json!({"kind": "backup", "source": "left"});
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let left = directory.path().join("FirstScheduled-left");
        let right = directory.path().join("FirstScheduled-right");
        fs::write(left.join("note"), b"first unattended backup").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let key = json!({"id": created["id"]});
        let due = service.scheduler.started() + std::time::Duration::from_secs(61);

        assert_eq!(run_due_started(&service, due).await, [id]);
        let result = settled(&service, &key).await;
        assert_eq!(result["state"], "finished", "{result}");
        assert_eq!(result["result"]["copied"], 1);
        assert_eq!(
            fs::read(right.join("note")).unwrap(),
            b"first unattended backup"
        );
    }

    #[tokio::test]
    async fn scheduled_review_and_removal_settings_are_independent() {
        for review in ["automatic", "required"] {
            for removal in ["enabled", "disabled"] {
                let (directory, service) = fixture();
                let mut input = input(directory.path(), "Policies");
                input["mode"] = json!({"kind": "backup", "source": "left"});
                input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
                input["options"]["review_policy"] = json!(review);
                input["options"]["removal_protection"] = json!(removal);
                fs::write(directory.path().join("Policies-left/file"), b"copy").unwrap();
                let pair = service
                    .handle(Request::call(1, PAIR_CREATE, Some(input)))
                    .await
                    .unwrap();
                let id = pair["id"].as_str().unwrap().parse().unwrap();
                let key = json!({"id": pair["id"]});
                let due = service.scheduler.started() + std::time::Duration::from_secs(61);
                assert_eq!(run_due_started(&service, due).await, [id]);
                let result = settled(&service, &key).await;
                let expected = if review == "required" {
                    "needsApproval"
                } else {
                    "finished"
                };
                assert_eq!(result["state"], expected, "{review}/{removal}: {result}");
                assert_eq!(
                    directory.path().join("Policies-right/file").exists(),
                    review == "automatic"
                );
                if review == "required" {
                    // A stopped run remains held, without another scheduled scan.
                    assert!(
                        service
                            .run_due(due + std::time::Duration::from_secs(61))
                            .is_empty()
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn an_automatic_backup_uses_fresh_changes_after_an_optional_preview() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Churning");
        input["mode"] = json!({"kind": "backup", "source": "left"});
        let left = directory.path().join("Churning-left");
        let right = directory.path().join("Churning-right");
        fs::write(left.join("note"), b"before review").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        service
            .handle(Request::call(2, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["state"], "previewed");
        fs::write(left.join("note"), b"changed while reviewing").unwrap();
        fs::write(left.join("new"), b"new since preview").unwrap();

        let run = json!({"id": created["id"], "approved_left_deletions": 0,
                         "approved_right_deletions": 0});
        service
            .handle(Request::call(3, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        let result = settled(&service, &key).await;
        assert_eq!(result["state"], "finished", "{result}");
        assert_eq!(result["result"]["copied"], 2);
        assert_eq!(
            fs::read(right.join("note")).unwrap(),
            b"changed while reviewing"
        );
        assert_eq!(fs::read(right.join("new")).unwrap(), b"new since preview");
    }

    #[tokio::test]
    async fn optional_preview_does_not_block_the_next_automatic_backup() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "PreviewedBackup");
        input["mode"] = json!({"kind": "backup", "source": "left"});
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let left = directory.path().join("PreviewedBackup-left");
        let right = directory.path().join("PreviewedBackup-right");
        fs::write(left.join("file"), b"previewed").unwrap();
        let pair = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let id = pair["id"].as_str().unwrap().parse().unwrap();
        let key = json!({"id": pair["id"]});
        service
            .handle(Request::call(2, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["state"], "previewed");
        fs::write(left.join("file"), b"changed since preview").unwrap();
        let due = service.scheduler.started() + std::time::Duration::from_secs(61);
        assert_eq!(run_due_started(&service, due).await, [id]);
        assert_eq!(settled(&service, &key).await["state"], "finished");
        assert_eq!(
            fs::read(right.join("file")).unwrap(),
            b"changed since preview"
        );
    }

    #[tokio::test]
    async fn previews_and_runs_execute_as_background_jobs() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Docs");
        input["options"]["review_policy"] = json!("required");
        let left = directory.path().join("Docs-left");
        let right = directory.path().join("Docs-right");
        fs::write(left.join("file"), b"data").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        assert_eq!(
            service
                .handle(Request::call(2, SYNC_STATUS, Some(key.clone())))
                .await
                .unwrap()["state"],
            "idle"
        );

        let started = service
            .handle(Request::call(3, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(started["state"], "working");
        assert_eq!(started["job"], "preview");
        let previewed = settled(&service, &key).await;
        assert_eq!(previewed["state"], "previewed", "{previewed}");
        assert_eq!(previewed["preview"]["counts"]["copies"], 1);
        assert_eq!(
            previewed["preview"]["items"][0]["action"],
            json!({"kind": "copy", "to": "right"})
        );
        assert!(!right.join("file").exists());

        // The pair opted into review. An unreviewed run stops with the
        // plan a person must see; nothing is written.
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        service
            .handle(Request::call(4, SYNC_RUN, Some(run.clone())))
            .await
            .unwrap();
        let held = settled(&service, &key).await;
        assert_eq!(held["state"], "needsApproval", "{held}");
        assert_eq!(held["preview"]["counts"]["copies"], 1);
        assert!(!right.join("file").exists());
        assert!(!right.join(".foldover/id").exists());

        // The same plan named by the held preview's token is reviewed
        // and runs.
        let mut reviewed = run.clone();
        reviewed["review_token"] = held["preview"]["review_token"].clone();
        service
            .handle(Request::call(4, SYNC_RUN, Some(reviewed)))
            .await
            .unwrap();
        let finished = settled(&service, &key).await;
        assert_eq!(finished["state"], "finished", "{finished}");
        assert_eq!(finished["result"]["copied"], 1);
        assert_eq!(finished["result"]["failure_count"], 0);
        assert_eq!(fs::read(right.join("file")).unwrap(), b"data");
        assert!(right.join(".foldover/id").exists());

        // Configuration requests stay available, and the capability says so.
        let status = service
            .handle(Request::call(5, DAEMON_STATUS, None))
            .await
            .unwrap();
        assert_eq!(status["capability"], "sync");
    }

    #[tokio::test]
    async fn scan_errors_are_visible_in_previews_and_results_without_blocking_safe_copies() {
        use foldover_proto::local::SYNC_ITEM_LIMIT;

        let (directory, service) = fixture();
        let input = input(directory.path(), "Docs");
        let left = directory.path().join("Docs-left");
        let right = directory.path().join("Docs-right");
        fs::write(left.join("safe.txt"), b"copy me").unwrap();
        let failures = SYNC_ITEM_LIMIT + 1;
        for index in 0..failures {
            fs::write(left.join(format!("._sidecar-{index}")), b"metadata").unwrap();
        }
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        service
            .handle(Request::call(2, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&service, &key).await;
        assert_eq!(previewed["state"], "previewed", "{previewed}");
        let preview = &previewed["preview"];
        assert_eq!(preview["counts"]["copies"], 1);
        assert_eq!(preview["items"].as_array().unwrap().len(), 1);
        assert_eq!(preview["failure_count"], failures);
        assert_eq!(
            preview["failures"].as_array().unwrap().len(),
            SYNC_ITEM_LIMIT - 1
        );
        assert!(
            preview["failures"][0]["message"]
                .as_str()
                .unwrap()
                .contains("Folder A")
        );

        let run = json!({"id": created["id"], "approved_left_deletions": 0,
            "approved_right_deletions": 0, "review_token": preview["review_token"]});
        service
            .handle(Request::call(3, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        let finished = settled(&service, &key).await;
        assert_eq!(finished["state"], "finished", "{finished}");
        assert_eq!(finished["result"]["copied"], 1);
        assert_eq!(finished["result"]["failure_count"], failures);
        let shown = preview["failures"].as_array().unwrap();
        let reported = finished["result"]["failures"].as_array().unwrap();
        assert_eq!(reported.len(), SYNC_ITEM_LIMIT);
        assert_eq!(&reported[..shown.len()], shown.as_slice());
        assert_eq!(fs::read(right.join("safe.txt")).unwrap(), b"copy me");
        assert!(!right.join("._sidecar-0").exists());
    }

    #[tokio::test]
    async fn sync_requests_validate_their_parameters() {
        let (_directory, service) = fixture();
        for (method, params) in [
            (SYNC_PREVIEW, json!({"id": "bad"})),
            (SYNC_STATUS, json!({})),
            (SYNC_RUN, json!({"id": "01010101010101010101010101010101"})),
        ] {
            assert_eq!(
                service
                    .handle(Request::call(1, method, Some(params)))
                    .await
                    .unwrap_err()
                    .code(),
                INVALID_PARAMS
            );
        }
        let missing = json!({"id": "01010101010101010101010101010101"});
        assert_eq!(
            service
                .handle(Request::call(2, SYNC_PREVIEW, Some(missing)))
                .await
                .unwrap_err()
                .code(),
            PAIR_NOT_FOUND
        );
    }

    #[tokio::test]
    async fn scheduled_pairs_run_unattended_once_due_after_a_first_sync() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Notes");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let left = directory.path().join("Notes-left");
        fs::write(left.join("a"), b"a").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        assert_eq!(
            created["configuration"]["options"]["schedule"]["minutes"],
            1
        );
        let key = json!({"id": created["id"]});
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);

        assert_eq!(first_sync(&service, &key).await["result"]["copied"], 1);

        fs::write(left.join("b"), b"b").unwrap();
        assert!(service.run_due(at(30)).is_empty());
        assert_eq!(run_due_started(&service, at(61)).await.len(), 1);
        let finished = settled(&service, &key).await;
        assert_eq!(finished["result"]["copied"], 1, "{finished}");
        assert!(service.run_due(at(90)).is_empty());
        assert_eq!(run_due_started(&service, at(122)).await.len(), 1);
        settled(&service, &key).await;
    }

    /// ADR 0022: an interval that passed on the wall clock while the Mac
    /// slept or the agent was off is due, though the agent has been awake
    /// for seconds. Here the recorded run stands in for the last sync
    /// before a restart.
    #[tokio::test]
    async fn an_interval_missed_while_asleep_or_off_runs_once() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Notes");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 24 * 60});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);
        assert_eq!(first_sync(&service, &key).await["state"], "finished");

        // The same day: nothing is due.
        assert!(run_due_started(&service, at(30)).await.is_empty());

        // The next day on the wall clock, a minute of awake time later.
        let tomorrow = SystemTime::now() + std::time::Duration::from_secs(25 * 60 * 60);
        service.scheduler.set_wall(move || tomorrow);
        assert_eq!(run_due_started(&service, at(60)).await, [id]);
        assert_eq!(settled(&service, &key).await["state"], "finished");

        // That start covers the interval.
        assert!(run_due_started(&service, at(90)).await.is_empty());
    }

    /// A run the agent before this one was running when it stopped, as a
    /// start finds it (ADR 0055).
    fn interrupt(
        service: &Service,
        id: PairId,
        run: foldover_engine::WritingRun,
        resume: foldover_engine::Resume,
        unclean: bool,
    ) {
        let mut engine = service.engine.lock().unwrap();
        let revision = engine.active_pair(id).unwrap().revision();
        engine
            .admit_run(id, SystemTime::now(), run, revision, resume)
            .unwrap();
        let interrupted = engine
            .interrupted_at_start(if unclean { Unclean } else { Clean })
            .unwrap();
        let revisions = std::collections::HashMap::from([(id, revision)]);
        drop(engine);
        service.jobs.load_interrupted(&interrupted, &revisions);
    }

    #[tokio::test]
    async fn a_scheduled_run_the_agent_stopped_during_continues_once_its_holds_allow() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Notes");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 24 * 60});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);
        assert_eq!(first_sync(&service, &key).await["state"], "finished");
        assert!(run_due_started(&service, at(30)).await.is_empty());

        interrupt(
            &service,
            id,
            foldover_engine::WritingRun::Scheduled,
            foldover_engine::Resume::Auto,
            false,
        );
        let status = service
            .handle(Request::call(2, SYNC_STATUS, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(status["state"], "interrupted");
        assert_eq!(status["resumes"], true);

        // A pause holds it, as it holds every automatic sync.
        service
            .handle(Request::call(3, PAIR_PAUSE, Some(key.clone())))
            .await
            .unwrap();
        assert!(run_due_started(&service, at(60)).await.is_empty());
        service
            .handle(Request::call(4, PAIR_RESUME, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(run_due_started(&service, at(90)).await, [id]);
        assert_eq!(settled(&service, &key).await["state"], "finished");
        let newest = service.engine.lock().unwrap().history(id, 1).unwrap();
        assert_eq!(newest[0].trigger, foldover_engine::RunTrigger::Scheduled);

        // Finished, it leaves nothing to continue.
        assert!(
            service
                .engine
                .lock()
                .unwrap()
                .interrupted_at_start(Clean)
                .unwrap()
                .is_empty()
        );
        assert!(run_due_started(&service, at(120)).await.is_empty());
    }

    /// ADR 0056: what a run copies into a local folder is stored as it
    /// landed, so the next run reuses every version it wrote, reading no
    /// file, and finds nothing to store.
    #[tokio::test]
    async fn the_run_after_a_sync_reuses_what_it_wrote_unread() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let left = directory.path().join("Docs-left");
        // Outside the racy window, so a stat can prove them unchanged.
        let settled = SystemTime::now() - std::time::Duration::from_secs(60 * 60);
        for name in ["a.txt", "b.txt"] {
            fs::write(left.join(name), name).unwrap();
            fs::File::options()
                .write(true)
                .open(left.join(name))
                .unwrap()
                .set_modified(settled)
                .unwrap();
        }
        let synced = first_sync(&service, &key).await;
        assert_eq!(synced["result"]["copied"], 2, "{synced}");

        let inputs = service
            .engine
            .lock()
            .unwrap()
            .capture_run_inputs(id)
            .unwrap()
            .decode()
            .unwrap();
        let next = foldover_engine::PairRun::prepare(
            inputs,
            &mut || foldover_types::ScanControl::Continue,
            &foldover_engine::NoProgress,
        )
        .unwrap();
        assert!(!next.snapshot_changed(Side::Right));
        assert!(!next.snapshot_changed(Side::Left));
    }

    /// Declining an interrupted sync while its continuation is starting
    /// stops that start: the job still reads interrupted until it
    /// publishes, so the decline must reach the claim.
    #[tokio::test]
    async fn declining_an_interrupted_sync_stops_a_continuation_that_is_starting() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(first_sync(&service, &key).await["state"], "finished");
        interrupt(
            &service,
            id,
            foldover_engine::WritingRun::Scheduled,
            foldover_engine::Resume::Auto,
            false,
        );

        let chosen = service.jobs.resumable()[&id];
        let (cancel, _claim) = service.jobs.hold_claim(id, chosen);
        service
            .handle(Request::call(2, SYNC_CANCEL, Some(key)))
            .await
            .unwrap();
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[tokio::test]
    async fn a_persons_interrupted_sync_continues_as_theirs_and_stops_at_the_fuse() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Photos")),
            ))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let left = directory.path().join("Photos-left");
        let right = directory.path().join("Photos-right");
        for index in 0..60 {
            fs::write(left.join(format!("photo-{index}")), b"p").unwrap();
        }
        assert_eq!(first_sync_slow(&service, &key).await["state"], "finished");
        let at = |seconds| service.scheduler.started() + std::time::Duration::from_secs(seconds);

        // A manual pair: nothing schedules it, but its interrupted sync
        // continues at once, recorded as the person's.
        fs::write(left.join("new"), b"n").unwrap();
        interrupt(
            &service,
            id,
            foldover_engine::WritingRun::Manual,
            foldover_engine::Resume::Auto,
            false,
        );
        assert!(matches!(
            service.jobs.resumable().get(&id),
            Some(Work::Resume(foldover_engine::WritingRun::Manual))
        ));
        assert_eq!(run_due_started(&service, at(30)).await, [id]);
        assert_eq!(settled(&service, &key).await["state"], "finished");
        assert!(right.join("new").exists());
        let newest = service.engine.lock().unwrap().history(id, 1).unwrap();
        assert_eq!(newest[0].trigger, foldover_engine::RunTrigger::Manual);
        assert!(run_due_started(&service, at(60)).await.is_empty());

        // Deleting more than a person's sync may without asking stops it
        // for them, as their own sync would.
        for index in 0..60 {
            fs::remove_file(left.join(format!("photo-{index}"))).unwrap();
        }
        interrupt(
            &service,
            id,
            foldover_engine::WritingRun::Manual,
            foldover_engine::Resume::Auto,
            false,
        );
        assert_eq!(run_due_started(&service, at(90)).await, [id]);
        assert_eq!(settled_slow(&service, &key).await["state"], "needsApproval");
        assert!(right.join("photo-0").exists());

        // Settings changed since it started: it waits for the person.
        let (revision, interrupted) = {
            let mut engine = service.engine.lock().unwrap();
            let revision = engine.active_pair(id).unwrap().revision();
            engine
                .admit_run(
                    id,
                    SystemTime::now(),
                    foldover_engine::WritingRun::Manual,
                    revision,
                    foldover_engine::Resume::Auto,
                )
                .unwrap();
            (revision, engine.interrupted_at_start(Clean).unwrap())
        };
        let changed = std::collections::HashMap::from([(id, revision + 1)]);
        service.jobs.load_interrupted(&interrupted, &changed);
        assert!(service.jobs.resumable().is_empty());
        // A tick that chose the pair before then cannot start it.
        assert!(
            service
                .jobs
                .start(
                    &service.engine,
                    id,
                    sync::Work::Resume(foldover_engine::WritingRun::Manual)
                )
                .is_err()
        );
        // A setting saved during the sync, still waiting when the agent
        // stopped, would take effect as the continuation starts: it waits
        // for the person instead.
        interrupt(
            &service,
            id,
            foldover_engine::WritingRun::Manual,
            foldover_engine::Resume::Auto,
            false,
        );
        assert_eq!(service.jobs.resumable().len(), 1);
        {
            let mut engine = service.engine.lock().unwrap();
            let active = engine.active_pair(id).unwrap();
            let options = active
                .draft()
                .options()
                .clone()
                .with_filters(foldover_types::Filters::new(vec!["*.raw".into()]).unwrap());
            let edited = active.draft().clone().with_options(options);
            engine
                .defer_pair_update(id, active.revision(), &edited)
                .unwrap();
        }
        assert!(
            service
                .jobs
                .start(
                    &service.engine,
                    id,
                    sync::Work::Resume(foldover_engine::WritingRun::Manual)
                )
                .is_err()
        );
        let status = service
            .handle(Request::call(9, SYNC_STATUS, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(
            (&status["state"], &status["resumes"]),
            (&json!("interrupted"), &json!(false))
        );
    }

    #[tokio::test]
    async fn an_unreadable_crash_record_holds_the_interrupted_run() {
        let (directory, service) = fixture();
        let mut settings = input(directory.path(), "Notes");
        settings["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(settings)))
            .await
            .unwrap();
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        {
            let mut engine = service.engine.lock().unwrap();
            let revision = engine.active_pair(id).unwrap().revision();
            engine
                .admit_run(
                    id,
                    SystemTime::now(),
                    foldover_engine::WritingRun::Manual,
                    revision,
                    foldover_engine::Resume::Auto,
                )
                .unwrap();
        }
        drop(service);
        let state = directory.path().join("state");
        fs::create_dir(state.join("unclean-stops")).unwrap();
        let reopen = || {
            let engine = Engine::open(&StateLocation::Directory(state.clone())).unwrap();
            Service::start(engine, SystemTime::now()).unwrap()
        };
        let service = reopen();
        assert!(service.jobs.resumable().is_empty());
        assert!(
            service
                .jobs
                .start(&service.engine, id, sync::Work::Scheduled)
                .is_err()
        );
        drop(service);
        fs::remove_dir(state.join("unclean-stops")).unwrap();
        let service = reopen();
        assert!(matches!(
            service.jobs.status(id),
            foldover_proto::local::SyncStatus::Interrupted { resumes: false, .. }
        ));
    }

    #[tokio::test]
    async fn a_due_schedule_cannot_replace_an_interrupted_persons_sync() {
        let (directory, service) = fixture();
        let mut settings = input(directory.path(), "Notes");
        settings["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(settings)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(first_sync(&service, &key).await["state"], "finished");
        interrupt(
            &service,
            id,
            foldover_engine::WritingRun::Manual,
            foldover_engine::Resume::Auto,
            false,
        );
        // A cadence tick that chose ordinary scheduled work before recovery was loaded.
        assert!(
            service
                .jobs
                .start(&service.engine, id, sync::Work::Scheduled)
                .is_err()
        );
        let (revision, runs) = {
            let mut engine = service.engine.lock().unwrap();
            (
                engine.active_pair(id).unwrap().revision(),
                engine.interrupted_at_start(Clean).unwrap(),
            )
        };
        service.jobs.load_interrupted(
            &runs,
            &std::collections::HashMap::from([(id, revision + 1)]),
        );
        let overdue = service.scheduler.started() + std::time::Duration::from_secs(120);
        assert!(run_due_started(&service, overdue).await.is_empty());
        assert!(
            service
                .jobs
                .start(&service.engine, id, sync::Work::Scheduled)
                .is_err()
        );
        assert!(matches!(
            service.jobs.status(id),
            foldover_proto::local::SyncStatus::Interrupted { resumes: false, .. }
        ));
        // A person can still preview the pair.
        service
            .jobs
            .start(&service.engine, id, sync::Work::Preview)
            .unwrap();
        assert_eq!(settled(&service, &key).await["state"], "previewed");
    }

    #[tokio::test]
    async fn a_stale_scheduled_continuation_cannot_start_after_dismissal() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Notes")),
            ))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        interrupt(
            &service,
            id,
            foldover_engine::WritingRun::Scheduled,
            foldover_engine::Resume::Auto,
            false,
        );
        let chosen = service.jobs.resumable()[&id];
        service
            .handle(Request::call(2, SYNC_CANCEL, Some(key)))
            .await
            .unwrap();
        assert!(service.jobs.start(&service.engine, id, chosen).is_err());
    }

    #[tokio::test]
    async fn declined_and_crash_looping_interrupted_runs_do_not_continue() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Photos")),
            ))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(first_sync(&service, &key).await["state"], "finished");

        // A person's sync waits for the next one; cancelling declines it.
        interrupt(
            &service,
            id,
            foldover_engine::WritingRun::Manual,
            foldover_engine::Resume::Manual,
            false,
        );
        let status = service
            .handle(Request::call(2, SYNC_STATUS, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(
            (&status["state"], &status["resumes"]),
            (&json!("interrupted"), &json!(false))
        );
        let cancelled = service
            .handle(Request::call(3, SYNC_CANCEL, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(cancelled["state"], "idle");
        assert!(
            service
                .engine
                .lock()
                .unwrap()
                .interrupted_at_start(Clean)
                .unwrap()
                .is_empty()
        );

        // Two unclean stops during it and the run it continued: it waits.
        for _ in 0..2 {
            interrupt(
                &service,
                id,
                foldover_engine::WritingRun::Scheduled,
                foldover_engine::Resume::Auto,
                true,
            );
        }
        let status = service
            .handle(Request::call(4, SYNC_STATUS, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(
            (&status["state"], &status["resumes"]),
            (&json!("interrupted"), &json!(false))
        );
        assert!(service.jobs.resumable().is_empty());
    }

    /// ADR 0055: a run the agent stopped uncleanly during twice waits for
    /// a person. A killed run leaves its pair's schedule due, so the
    /// schedule must not start it either, or a run that crashes the agent
    /// would be restarted for ever.
    #[tokio::test]
    async fn a_crash_looping_run_is_not_restarted_by_its_schedule() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Notes");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);
        assert_eq!(first_sync(&service, &key).await["state"], "finished");

        for _ in 0..2 {
            interrupt(
                &service,
                id,
                foldover_engine::WritingRun::Scheduled,
                foldover_engine::Resume::Auto,
                true,
            );
        }
        // The interval has passed, as it had when the killed run started.
        assert!(run_due_started(&service, at(61)).await.is_empty());
        assert!(
            service
                .jobs
                .start(&service.engine, id, sync::Work::Scheduled)
                .is_err()
        );
        let status = service
            .handle(Request::call(2, SYNC_STATUS, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(
            (&status["state"], &status["resumes"]),
            (&json!("interrupted"), &json!(false))
        );

        // A person's sync is theirs to try; once it finishes, the
        // schedule goes on.
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        service
            .handle(Request::call(3, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["state"], "finished");
        assert_eq!(run_due_started(&service, at(122)).await, [id]);
        assert_eq!(settled(&service, &key).await["state"], "finished");
    }

    /// A person who previews an interrupted pair, or tries to undo it, has
    /// taken it in hand: nothing continues it by itself afterwards, in
    /// this agent or after the next start.
    #[tokio::test]
    async fn previewing_or_undoing_an_interrupted_sync_ends_its_continuation() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Photos")),
            ))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(first_sync(&service, &key).await["state"], "finished");

        for (method, state) in [(SYNC_PREVIEW, "previewed"), (SYNC_UNDO, "failed")] {
            interrupt(
                &service,
                id,
                foldover_engine::WritingRun::Manual,
                foldover_engine::Resume::Auto,
                false,
            );
            assert_eq!(service.jobs.resumable().len(), 1);
            service
                .handle(Request::call(2, method, Some(key.clone())))
                .await
                .unwrap();
            assert_eq!(settled(&service, &key).await["state"], state, "{method}");
            assert!(service.jobs.resumable().is_empty(), "{method}");
            // The next agent start finds nothing to continue.
            assert!(
                service
                    .engine
                    .lock()
                    .unwrap()
                    .interrupted_at_start(Clean)
                    .unwrap()
                    .is_empty(),
                "{method}"
            );
        }
    }

    /// ADR 0055: every result ends a run's admission. A panic that held
    /// the engine lock fails the jobs after it; a run that ends so ended
    /// in this agent, and the next start must not take it for interrupted
    /// and continue it.
    #[tokio::test]
    async fn a_run_that_ends_on_a_poisoned_engine_is_not_found_interrupted() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Music")),
            ))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(first_sync(&service, &key).await["state"], "finished");

        let (reached, release) = service.jobs.gate_job();
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        service
            .handle(Request::call(2, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        tokio::task::spawn_blocking(move || {
            reached
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
        })
        .await
        .unwrap();
        let engine = Arc::clone(&service.engine);
        let panicked = std::thread::spawn(move || {
            let _guard = engine.lock().unwrap();
            panic!("injected failure")
        })
        .join();
        assert!(panicked.is_err());
        release.send(()).unwrap();
        for _ in 0..3_000 {
            if !service.jobs.is_working(id) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let ended = service.jobs.status(id);
        assert!(matches!(ended, SyncStatus::Failed { .. }), "{ended:?}");

        assert!(
            service
                .engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .interrupted_at_start(Clean)
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn failed_scheduled_runs_retry_at_the_next_cadence() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Notes");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let key = json!({"id": created["id"]});
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);

        first_sync(&service, &key).await;
        assert_eq!(run_due_started(&service, at(61)).await, [id]);
        settled(&service, &key).await;

        // Model that scheduled attempt publishing a failure. Its recorded
        // start still owns this cadence; failure adds no arbitrary backoff.
        service.jobs.force_status(
            id,
            SyncStatus::Failed {
                message: "read error".into(),
            },
        );
        assert!(service.run_due(at(90)).is_empty());
        assert_eq!(run_due_started(&service, at(122)).await, [id]);
        settled(&service, &key).await;
    }

    #[tokio::test]
    async fn daily_pairs_catch_up_a_missed_moment_once_at_the_next_tick() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Notes");
        input["options"]["schedule"] = json!({"kind": "daily", "at_minutes": 60, "days":
            ["monday","tuesday","wednesday","thursday","friday","saturday","sunday"]});
        let left = directory.path().join("Notes-left");
        fs::write(left.join("a"), b"a").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);
        let local_now = || local_time(SystemTime::now());

        // Routine review is off by default (ADR 0020), so nothing holds a
        // pair without a recorded run: every past moment counts as missed
        // and its first sync starts at the first check (ADR 0039).
        assert_eq!(
            run_due_started_at(&service, at(10), local_now()).await,
            [id]
        );
        assert_eq!(settled(&service, &key).await["state"], "finished");
        // Nothing is due while the local clock is missing.
        assert!(
            service
                .run_due_at(at(15), Environment::now(), None)
                .is_empty()
        );

        // A scheduled moment newer than the last run's start is due
        // once; here "tomorrow" stands in for a moment the agent missed.
        let tomorrow = local_time(SystemTime::now() + std::time::Duration::from_secs(86400));
        assert_eq!(run_due_started_at(&service, at(20), tomorrow).await, [id]);
        let finished = settled(&service, &key).await;
        assert_eq!(finished["state"], "finished", "{finished}");

        // The recorded start covers today's scheduled moment already.
        assert!(
            run_due_started_at(&service, at(30), local_now())
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn conflicts_are_resolved_from_the_latest_preview() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Draft");
        let (left, right) = (
            directory.path().join("Draft-left"),
            directory.path().join("Draft-right"),
        );
        fs::write(left.join("text"), b"base").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        first_sync(&service, &key).await;
        fs::write(left.join("text"), b"left").unwrap();
        fs::write(right.join("text"), b"right").unwrap();

        let resolve = json!({"id": created["id"], "path": b"text", "keep": "right"});
        assert_eq!(
            service
                .handle(Request::call(3, SYNC_RESOLVE, Some(resolve.clone())))
                .await
                .unwrap_err()
                .code(),
            foldover_proto::local::PREVIEW_REQUIRED
        );
        service
            .handle(Request::call(4, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&service, &key).await;
        assert_eq!(previewed["preview"]["counts"]["conflicts"], 1);
        // The choice must name the preview it was made from.
        let mut resolve = resolve.clone();
        resolve["review_token"] = previewed["preview"]["review_token"].clone();
        service
            .handle(Request::call(5, SYNC_RESOLVE, Some(resolve)))
            .await
            .unwrap();

        service
            .handle(Request::call(6, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&service, &key).await;
        assert_eq!(
            previewed["preview"]["counts"]["conflicts"], 0,
            "{previewed}"
        );
        assert_eq!(previewed["preview"]["counts"]["copies"], 1);
        service
            .handle(Request::call(7, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["result"]["copied"], 1);
        assert_eq!(fs::read(left.join("text")).unwrap(), b"right");
    }

    #[tokio::test]
    async fn changed_pairs_catch_up_then_run_once_quiet_and_hourly() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Live");
        input["options"]["schedule"] = json!({"kind": "onChange"});
        fs::write(directory.path().join("Live-left/a"), b"a").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);

        // Nothing watched the folders before the first tick. Without a
        // volume history to replay, that counts as a change; the pair runs
        // once it has been quiet for 10 s.
        assert!(service.run_due(at(10)).is_empty());
        caught_up(&service).await;
        assert_eq!(run_due_started(&service, at(20)).await, [id]);
        settled(&service, &key).await;
        service.mark_changed(id, at(30));
        assert!(service.run_due(at(32)).is_empty());
        assert_eq!(run_due_started(&service, at(40)).await, [id]);
        settled(&service, &key).await;
        assert!(service.run_due(at(50)).is_empty());
        assert_eq!(run_due_started(&service, at(40 + 3_600)).await, [id]);
        settled(&service, &key).await;
    }

    #[tokio::test]
    async fn a_replay_that_finds_nothing_starts_no_run() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Quiet");
        input["options"]["schedule"] = json!({"kind": "onChange"});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        let replayed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        service.scheduler.set_away({
            let replayed = std::sync::Arc::clone(&replayed);
            move |pair, _, _| {
                assert_eq!(pair.id(), id);
                replayed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                false
            }
        });
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);

        assert!(service.run_due(at(10)).is_empty());
        caught_up(&service).await;
        assert!(run_due_started(&service, at(30)).await.is_empty());
        assert!(service.run_due(at(40)).is_empty());
        assert_eq!(replayed.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn invalid_filter_rules_are_rejected_when_saved() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Rules");
        input["options"]["filters"] = json!(["a{"]);
        assert_eq!(
            service
                .handle(Request::call(1, PAIR_CREATE, Some(input.clone())))
                .await
                .unwrap_err()
                .code(),
            INVALID_PARAMS
        );
        input["options"]["filters"] = json!(["*.tmp", "!keep.tmp"]);
        let created = service
            .handle(Request::call(2, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        assert_eq!(
            created["configuration"]["options"]["filters"],
            json!(["*.tmp", "!keep.tmp"])
        );
    }

    #[tokio::test]
    async fn a_missing_canary_fails_the_sync_before_anything_writes() {
        let (directory, service) = fixture();
        let mut invalid = input(directory.path(), "Bad");
        invalid["options"]["canary"] = json!(b".foldover/id".as_slice());
        assert_eq!(
            service
                .handle(Request::call(0, PAIR_CREATE, Some(invalid)))
                .await
                .unwrap_err()
                .code(),
            INVALID_PARAMS
        );

        let mut input = input(directory.path(), "Docs");
        input["options"]["canary"] = json!(b"docs/canary.txt".as_slice());
        let left = directory.path().join("Docs-left");
        let right = directory.path().join("Docs-right");
        fs::create_dir(left.join("docs")).unwrap();
        fs::write(left.join("docs/canary.txt"), b"canary").unwrap();
        fs::write(left.join("file"), b"data").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        assert_eq!(
            created["configuration"]["options"]["canary"],
            json!(b"docs/canary.txt".as_slice())
        );
        let key = json!({"id": created["id"]});

        // Missing on the right: the run fails before any write, even the
        // identity files a first run would record.
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        service
            .handle(Request::call(2, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        let failed = settled(&service, &key).await;
        assert_eq!(failed["state"], "failed", "{failed}");
        assert!(
            failed["message"]
                .as_str()
                .unwrap()
                .contains("missing from the Right folder"),
            "{failed}"
        );
        assert!(!right.join(".foldover").exists());
        assert!(!right.join("file").exists());

        // Kept unchanged in both folders, the pair previews and syncs. The
        // right's copy carries the left's mtime, like a preserved copy would.
        fs::create_dir(right.join("docs")).unwrap();
        fs::write(right.join("docs/canary.txt"), b"canary").unwrap();
        let modified = fs::metadata(left.join("docs/canary.txt"))
            .unwrap()
            .modified()
            .unwrap();
        fs::File::open(right.join("docs/canary.txt"))
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let finished = first_sync(&service, &key).await;
        assert_eq!(finished["state"], "finished", "{finished}");
        assert_eq!(fs::read(right.join("file")).unwrap(), b"data");
    }

    #[tokio::test]
    async fn archived_items_are_listed_and_put_back_on_their_side() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        let left = directory.path().join("Docs-left");
        let right = directory.path().join("Docs-right");
        let key = json!({"id": created["id"]});
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        fs::write(left.join("file"), b"data").unwrap();
        first_sync(&service, &key).await;
        fs::remove_file(left.join("file")).unwrap();
        // The emptied left side archives on the right only after review.
        service
            .handle(Request::call(3, SYNC_RUN, Some(run.clone())))
            .await
            .unwrap();
        let stopped = settled(&service, &key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");
        let mut reviewed = run.clone();
        reviewed["review_token"] = stopped["preview"]["review_token"].clone();
        service
            .handle(Request::call(3, SYNC_RUN, Some(reviewed)))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["result"]["archived"], 1);

        let side = json!({
            "id": created["id"],
            "revision": created["revision"],
            "side": "right"
        });
        let runs = service
            .handle(Request::call(4, ARCHIVE_RUNS, Some(side)))
            .await
            .unwrap();
        assert_eq!(runs["more"], false);
        let name = runs["runs"][0]["name"].clone();
        let query = json!({
            "id": created["id"],
            "revision": created["revision"],
            "side": "right",
            "run": name,
            "after": null
        });
        let items = service
            .handle(Request::call(5, ARCHIVE_ITEMS, Some(query)))
            .await
            .unwrap();
        assert_eq!(items["items"], json!([{"path": b"file", "size": 4}]));

        let put_back = json!({
            "id": created["id"],
            "revision": created["revision"],
            "side": "right",
            "run": name,
            "path": b"file"
        });
        let placed = service
            .handle(Request::call(6, ARCHIVE_PUT_BACK, Some(put_back.clone())))
            .await
            .unwrap();
        assert_eq!(placed["path"], json!(b"file"));
        assert_eq!(fs::read(right.join("file")).unwrap(), b"data");
        let gone = service
            .handle(Request::call(7, ARCHIVE_PUT_BACK, Some(put_back)))
            .await
            .unwrap_err();
        assert_eq!(gone.code(), foldover_proto::local::ARCHIVE_NOT_FOUND);

        service
            .handle(Request::call(8, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["result"]["copied"], 1);
        assert_eq!(fs::read(left.join("file")).unwrap(), b"data");
    }

    const ARCHIVED_RUN: &str = "2026-10-18T09-30-00.123Z";

    /// One pair whose right folder holds an archived run of `count` items,
    /// named so path order is number order. Returns what `archive_page`
    /// and the items' folder need.
    async fn archived_pair(
        count: usize,
    ) -> (tempfile::TempDir, Service, Value, std::path::PathBuf) {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        let run = directory
            .path()
            .join("Docs-right/.foldover/archive")
            .join(ARCHIVED_RUN);
        fs::create_dir_all(&run).unwrap();
        for index in 0..count {
            fs::write(run.join(archived_name(index)), b"data").unwrap();
        }
        (directory, service, created, run)
    }

    fn archived_name(index: usize) -> String {
        format!("i-{index:05}")
    }

    /// The page after item `after`, as item names, and whether more follow.
    async fn archive_page(
        service: &Service,
        pair: &Value,
        after: Option<usize>,
    ) -> (Vec<String>, bool) {
        let after = after.map(|index| archived_name(index).into_bytes());
        let query = json!({
            "id": pair["id"],
            "revision": pair["revision"],
            "side": "right",
            "run": ARCHIVED_RUN,
            "after": after
        });
        let page = service
            .handle(Request::call(5, ARCHIVE_ITEMS, Some(query)))
            .await
            .unwrap();
        let page: foldover_proto::local::ArchiveItems = serde_json::from_value(page).unwrap();
        let names = page.items.into_iter();
        (
            names
                .map(|item| String::from_utf8(item.path).unwrap())
                .collect(),
            page.more,
        )
    }

    /// Paging crosses from one read-ahead to the next as a single walk
    /// would: every page full until the last.
    #[tokio::test]
    async fn an_archived_run_pages_whole_across_read_aheads() {
        const ITEMS: usize = 1_050;
        let (_directory, service, pair, _run) = archived_pair(ITEMS).await;

        let mut listed = Vec::new();
        loop {
            let after = listed.len().checked_sub(1);
            let (names, more) = archive_page(&service, &pair, after).await;
            listed.extend(names.iter().cloned());
            if !more {
                assert_eq!(
                    names.len(),
                    ITEMS % foldover_proto::local::ARCHIVE_ITEM_LIMIT
                );
                break;
            }
            assert_eq!(names.len(), foldover_proto::local::ARCHIVE_ITEM_LIMIT);
        }

        assert_eq!(listed, (0..ITEMS).map(archived_name).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn pages_reuse_what_the_first_read_and_the_first_page_reads_again() {
        let (_directory, service, pair, run) = archived_pair(250).await;
        archive_page(&service, &pair, None).await;

        // Only a page answered from memory can still name this item.
        fs::remove_file(run.join(archived_name(150))).unwrap();
        let (names, _) = archive_page(&service, &pair, Some(99)).await;
        assert!(names.contains(&archived_name(150)));

        // Opening the run shows what it holds now.
        archive_page(&service, &pair, None).await;
        let (names, _) = archive_page(&service, &pair, Some(99)).await;
        assert!(!names.contains(&archived_name(150)));
    }

    #[tokio::test]
    async fn putting_back_forgets_what_was_read() {
        let (directory, service, pair, _run) = archived_pair(250).await;
        archive_page(&service, &pair, None).await;

        let name = archived_name(150);
        let put_back = json!({
            "id": pair["id"],
            "revision": pair["revision"],
            "side": "right",
            "run": ARCHIVED_RUN,
            "path": name.as_bytes()
        });
        service
            .handle(Request::call(6, ARCHIVE_PUT_BACK, Some(put_back)))
            .await
            .unwrap();
        assert!(directory.path().join("Docs-right").join(&name).exists());

        let (names, _) = archive_page(&service, &pair, Some(99)).await;
        assert!(!names.contains(&name));
    }

    /// A job may archive or prune: what was read before it starts is
    /// dropped, and so is what a listing keeps while it runs.
    #[tokio::test]
    async fn a_job_forgets_what_was_read_when_it_starts_and_when_it_ends() {
        let (_directory, service, pair, run) = archived_pair(250).await;
        archive_page(&service, &pair, None).await;
        fs::remove_file(run.join(archived_name(150))).unwrap();

        let (reached, release) = service.jobs.gate_job();
        let key = json!({"id": pair["id"]});
        service
            .handle(Request::call(3, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        tokio::task::spawn_blocking(move || {
            reached
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
        })
        .await
        .unwrap();

        let (names, _) = archive_page(&service, &pair, Some(99)).await;
        assert!(!names.contains(&archived_name(150)));

        // What that page kept stops answering once the job ends.
        fs::remove_file(run.join(archived_name(160))).unwrap();
        let (names, _) = archive_page(&service, &pair, Some(99)).await;
        assert!(names.contains(&archived_name(160)));

        release.send(()).unwrap();
        settled(&service, &key).await;
        let (names, _) = archive_page(&service, &pair, Some(99)).await;
        assert!(!names.contains(&archived_name(160)));
    }

    #[tokio::test]
    async fn runs_but_not_previews_enter_the_history() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        fs::write(directory.path().join("Docs-left/file"), b"data").unwrap();
        let key = json!({"id": created["id"]});
        service
            .handle(Request::call(2, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&service, &key).await;
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0, "review_token": previewed["preview"]["review_token"]});
        service
            .handle(Request::call(3, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        settled(&service, &key).await;

        let history = service
            .handle(Request::call(4, HISTORY_LIST, Some(key)))
            .await
            .unwrap();
        let runs = history["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 1, "{history}");
        assert_eq!(runs[0]["trigger"], "manual");
        assert_eq!(runs[0]["outcome"], "completed");
        assert_eq!(runs[0]["copied"], 1);
        assert!(runs[0]["finished_ms"].as_u64() >= runs[0]["started_ms"].as_u64());
    }

    #[tokio::test]
    async fn saved_history_shows_readable_paths_without_rewriting_messages() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        let id = created["id"].as_str().unwrap().parse().unwrap();
        let message = format!(
            "Reading the Left folder failed: AppleDouble sidecar needs metadata \
             classification before scanning: SyncPath({:?})",
            b"jan/._LICENSE-linenoise"
        );
        history::record(
            &service.engine,
            id,
            Work::Scheduled,
            SystemTime::now(),
            &SyncStatus::Failed {
                message: message.clone(),
            },
        );

        let history = service
            .handle(Request::call(
                2,
                HISTORY_LIST,
                Some(json!({"id": created["id"]})),
            ))
            .await
            .unwrap();
        assert_eq!(
            history["runs"][0]["message"],
            "Reading the Left folder failed: AppleDouble sidecar needs metadata \
             classification before scanning: \"jan/._LICENSE-linenoise\""
        );
        let stored = service.engine.lock().unwrap().history(id, 1).unwrap();
        assert_eq!(stored[0].message.as_deref(), Some(message.as_str()));
    }

    /// A crash after publishing a writing checkpoint but before acknowledging it
    /// must leave both that file and the resumed run's file in the same Undo.
    #[tokio::test]
    async fn a_resumed_backup_recovers_the_prior_write_before_replacing_its_admission() {
        use foldover_engine::{
            Approval, Commit, NoProgress, PairRun, Resume, RunContext, TargetJournalEffect,
            TargetRun, WritingRun,
        };
        use foldover_types::ScanControl;

        let (directory, service) = fixture();
        let mut settings = input(directory.path(), "Backup");
        settings["mode"] = json!({"kind": "backup", "source": "left"});
        let pair = service
            .handle(Request::call(1, PAIR_CREATE, Some(settings)))
            .await
            .unwrap();
        let id: PairId = pair["id"].as_str().unwrap().parse().unwrap();
        let key = json!({"id": pair["id"]});
        let left = directory.path().join("Backup-left");
        let right = directory.path().join("Backup-right");
        fs::write(left.join("first"), b"before restart").unwrap();
        {
            let mut engine = service.engine.lock().unwrap();
            let started = SystemTime::now();
            let mut proceed = || ScanControl::Continue;
            engine.begin_target_catalog(id).unwrap();
            let pending = engine.capture_run_inputs(id).unwrap();
            let mut target = TargetRun::open(&pending, &mut proceed).unwrap().unwrap();
            let inputs = target.decode(pending, &mut proceed).unwrap();
            target
                .acknowledge(&mut |old, new, spent, effect| {
                    engine.acknowledge_target_catalog(id, 1, old, new, spent, effect)
                })
                .unwrap();
            engine
                .admit_run(id, started, WritingRun::Manual, 1, Resume::Auto)
                .unwrap();
            target.set_journal_continuation(engine.target_journal_continuation(id).unwrap());
            let run = PairRun::prepare(inputs, &mut proceed, &NoProgress).unwrap();
            let mut lost_ack = false;
            let result = run.execute(
                Approval::default(),
                RunContext::Reviewed,
                started,
                &mut |revision, commit| {
                    if matches!(commit, Commit::Identities { .. }) {
                        return engine.commit_run(id, revision, commit);
                    }
                    target.commit(commit, &mut |old, new, spent, effect| {
                        if effect == TargetJournalEffect::Wrote {
                            lost_ack = true;
                            return Err(std::io::Error::other(
                                "interrupted before local acknowledgement",
                            )
                            .into());
                        }
                        engine.acknowledge_target_catalog(id, revision, old, new, spent, effect)
                    })
                },
                &mut proceed,
                &NoProgress,
            );
            assert!(lost_ack && result.is_err());
        }
        assert_eq!(fs::read(right.join("first")).unwrap(), b"before restart");

        drop(service);
        let mut engine =
            Engine::open(&StateLocation::Directory(directory.path().join("state"))).unwrap();
        let interrupted = engine.interrupted_at_start(Unclean).unwrap();
        assert_eq!(interrupted.len(), 1);
        let service = Service::new(engine);
        service
            .jobs
            .load_interrupted(&interrupted, &std::collections::HashMap::from([(id, 1)]));
        fs::write(left.join("second"), b"after restart").unwrap();
        service
            .jobs
            .start(
                &service.engine,
                id,
                sync::Work::Resume(foldover_engine::WritingRun::Manual),
            )
            .unwrap();
        let finished = settled(&service, &key).await;
        assert_eq!(finished["result"]["copied"], 1, "{finished}");
        crate::purge::purge(&service.engine).await.unwrap();
        service
            .handle(Request::call(2, SYNC_UNDO, Some(key.clone())))
            .await
            .unwrap();
        let undone = settled(&service, &key).await;
        assert_eq!(undone["result"]["removed"], 2, "{undone}");
        assert!(!right.join("first").exists() && !right.join("second").exists());
    }

    /// A result and its history rows say what each archive holds for a
    /// run, also when the run only replaced files, so a client can link
    /// the run to its archived files without listing the archives.
    #[tokio::test]
    async fn results_and_history_count_what_each_archive_holds() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Docs");
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let (left, right) = (
            directory.path().join("Docs-left"),
            directory.path().join("Docs-right"),
        );
        fs::write(left.join("a"), b"v1").unwrap();
        fs::write(right.join("b"), b"v1").unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;

        // Each folder edits its own file, so the other's earlier version
        // is archived although nothing was removed.
        fs::write(left.join("a"), b"v2").unwrap();
        fs::write(right.join("b"), b"v2").unwrap();
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        service
            .handle(Request::call(2, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        let ran = settled(&service, &key).await;
        assert_eq!(ran["state"], "finished", "{ran}");
        assert_eq!(ran["result"]["archived"], 0, "{ran}");
        assert_eq!(
            ran["result"]["archived_in"],
            json!({"left": 1, "right": 1}),
            "{ran}"
        );

        // To put the earlier versions back, the undo archives what it moves.
        service
            .handle(Request::call(3, SYNC_UNDO, Some(key.clone())))
            .await
            .unwrap();
        let undone = settled(&service, &key).await;
        assert_eq!(undone["state"], "undone", "{undone}");
        assert_eq!(
            undone["result"]["archived_in"],
            json!({"left": 1, "right": 1}),
            "{undone}"
        );
        assert_eq!(fs::read(right.join("a")).unwrap(), b"v1");

        let history = service
            .handle(Request::call(4, HISTORY_LIST, Some(key.clone())))
            .await
            .unwrap();
        let counts = json!({"left": 1, "right": 1});
        assert_eq!(history["runs"][0]["trigger"], "undo", "{history}");
        assert_eq!(history["runs"][0]["archived_in"], counts, "{history}");
        assert_eq!(history["runs"][1]["trigger"], "manual", "{history}");
        assert_eq!(history["runs"][1]["archived"], 0, "{history}");
        assert_eq!(history["runs"][1]["archived_in"], counts, "{history}");
        assert_eq!(
            history["runs"][2]["archived_in"],
            json!({"left": 0, "right": 0}),
            "{history}"
        );
    }

    #[tokio::test]
    async fn undo_reverts_the_newest_sync_and_holds_automatic_runs() {
        for mode in ["sync", "backup", "mirror"] {
            undo_and_hold(mode).await;
        }
    }

    async fn undo_and_hold(mode: &str) {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Docs");
        if mode != "sync" {
            input["mode"] = json!({"kind": mode, "source": "left"});
        }
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let (left, right) = (
            directory.path().join("Docs-left"),
            directory.path().join("Docs-right"),
        );
        fs::write(left.join("keep"), b"k").unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        fs::write(left.join("new"), b"n").unwrap();
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        service
            .handle(Request::call(2, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["result"]["copied"], 1);

        let started = service
            .handle(Request::call(3, SYNC_UNDO, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(started["job"], "undo");
        let undone = settled(&service, &key).await;
        assert_eq!(undone["state"], "undone", "{undone}");
        assert_eq!(undone["result"]["removed"], 1);
        // The undo's archive holds that file, in the right folder.
        assert_eq!(
            undone["result"]["archived_in"],
            json!({"left": 0, "right": 1}),
            "{undone}"
        );
        assert_eq!(undone["result"]["not_undone_count"], 0);
        assert!(!right.join("new").exists());
        assert!(right.join("keep").exists());

        // An automatic run would redo the undo unseen; it waits for a person.
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);
        assert!(run_due_started(&service, at(600)).await.is_empty());
        assert_eq!(settled(&service, &key).await["state"], "undone");

        let history = service
            .handle(Request::call(4, HISTORY_LIST, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(history["runs"][0]["trigger"], "undo", "{history}");
        assert_eq!(history["runs"][0]["archived"], 1);
        assert_eq!(
            history["runs"][0]["archived_in"],
            json!({"left": 0, "right": 1}),
            "{history}"
        );

        // A restart forgets the undone status, not the hold.
        drop(service);
        let engine =
            Engine::open(&StateLocation::Directory(directory.path().join("state"))).unwrap();
        let service = Service::new(engine);
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);
        assert!(run_due_started(&service, at(600)).await.is_empty());

        // The undo spent the journal.
        service
            .handle(Request::call(5, SYNC_UNDO, Some(key.clone())))
            .await
            .unwrap();
        let again = settled(&service, &key).await;
        assert_eq!(again["state"], "failed");
        assert!(
            again["message"]
                .as_str()
                .unwrap()
                .contains("no sync to undo"),
            "{again}"
        );

        // Once a person syncs again, automatic runs resume.
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        service
            .handle(Request::call(6, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["result"]["copied"], 1);
        assert_eq!(run_due_started(&service, at(600)).await.len(), 1);
        settled(&service, &key).await;
        if mode != "sync" {
            crate::purge::purge(&service.engine).await.unwrap();
            assert!(
                fs::metadata(directory.path().join("state/state.db"))
                    .unwrap()
                    .len()
                    < 1024 * 1024
            );
            assert!(right.join(".foldover/state").is_dir());
            assert!(!left.join(".foldover/state").exists());
        }
    }

    #[tokio::test]
    async fn previewed_changes_can_go_the_other_way_or_wait_one_run() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        let (left, right) = (
            directory.path().join("Docs-left"),
            directory.path().join("Docs-right"),
        );
        fs::write(left.join("keep"), b"k").unwrap();
        fs::write(left.join("gone"), b"g").unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        fs::remove_file(left.join("gone")).unwrap();
        fs::write(left.join("later"), b"l").unwrap();
        fs::write(left.join("now"), b"n").unwrap();

        service
            .handle(Request::call(2, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&service, &key).await;
        let token = previewed["preview"]["review_token"].clone();
        let choose = |path: &[u8], keep: &str| json!({"id": created["id"], "path": path, "keep": keep, "review_token": token});
        // Keeping B's file copies it back to A instead of archiving it.
        service
            .handle(Request::call(
                3,
                SYNC_RESOLVE,
                Some(choose(b"gone", "right")),
            ))
            .await
            .unwrap();
        service
            .handle(Request::call(
                4,
                SYNC_RESOLVE,
                Some(choose(b"later", "skip")),
            ))
            .await
            .unwrap();
        // Stored, so an agent restart keeps it (ADR 0055).
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(service.engine.lock().unwrap().skips(id).unwrap().len(), 1);

        service
            .handle(Request::call(5, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let chosen = settled(&service, &key).await;
        assert_eq!(chosen["preview"]["counts"]["archives"], 0, "{chosen}");
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0, "review_token": chosen["preview"]["review_token"]});
        service
            .handle(Request::call(6, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["result"]["copied"], 2);
        assert_eq!(fs::read(left.join("gone")).unwrap(), b"g");
        assert!(right.join("now").exists());
        assert!(!right.join("later").exists());
        assert!(service.engine.lock().unwrap().skips(id).unwrap().is_empty());

        // A skip lasts one run.
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        service
            .handle(Request::call(7, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["result"]["copied"], 1);
        assert!(right.join("later").exists());
    }

    /// Opening the Mac-to-Mac view must not start the network, which
    /// would show the Local Network prompt before anything explains it.
    #[tokio::test]
    async fn peer_status_reports_mac_to_mac_off_without_starting_it() {
        let (_directory, service) = fixture();
        let status = service
            .handle(Request::call(1, PEER_STATUS, None))
            .await
            .unwrap();
        assert_eq!(status["device"], Value::Null);
        assert_eq!(status["devices"], json!([]));
        assert!(service.peers.get().is_none());
    }

    /// A user extended attribute both platforms sync.
    #[cfg(target_os = "linux")]
    const TAG: &str = "user.ch.lkmc.foldover.tag";
    #[cfg(not(target_os = "linux"))]
    const TAG: &str = "ch.lkmc.foldover.tag";

    fn tag(path: &Path, value: &[u8]) {
        rustix::fs::setxattr(path, TAG, value, rustix::fs::XattrFlags::empty()).unwrap();
    }

    fn tag_of(path: &Path) -> Option<Vec<u8>> {
        let mut value = vec![0; 64];
        let size = rustix::fs::getxattr(path, TAG, &mut value).ok()?;
        value.truncate(size);
        Some(value)
    }

    /// Two agents already paired with each other over loopback, as
    /// (A, B, A's device, B's device).
    async fn paired_agents() -> (
        (tempfile::TempDir, Service),
        (tempfile::TempDir, Service),
        foldover_types::DeviceId,
        foldover_types::DeviceId,
    ) {
        let loopback = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        let (a, b) = (fixture(), fixture());
        let identities = [
            foldover_engine::PeerIdentity::generate().unwrap(),
            foldover_engine::PeerIdentity::generate().unwrap(),
        ];
        let devices = identities
            .each_ref()
            .map(|identity| foldover_types::DeviceId::from_bytes(*identity.id().as_bytes()));
        let [a_identity, b_identity] = identities;
        for (service, other, name) in [(&a.1, devices[1], "Studio"), (&b.1, devices[0], "Laptop")] {
            service
                .engine
                .lock()
                .unwrap()
                .add_device(other, name.into())
                .unwrap();
        }
        for (service, identity) in [(&a.1, a_identity), (&b.1, b_identity)] {
            let link = peer::open(
                &service.engine,
                identity,
                loopback,
                foldover_engine::Presence::Unlisted,
                &service.safe_mode,
            )
            .await
            .unwrap();
            assert!(service.peers.set(link).is_ok());
        }
        let b_address = b.1.peers.get().unwrap().address().unwrap();
        a.1.peers.get().unwrap().reach(devices[1], b_address);
        (a, b, devices[0], devices[1])
    }

    /// Review of safe mode: a Mac in safe mode serves no folder to another
    /// Mac, as the work crashing its agent may be that Mac's syncs.
    #[tokio::test]
    async fn a_mac_in_safe_mode_serves_no_folders() {
        let ((a_directory, a), (_b_directory, b), a_device, b_device) = paired_agents().await;
        let shared = tempfile::tempdir().unwrap();
        fs::write(shared.path().join("one.jpg"), b"one").unwrap();
        let share = b
            .handle(Request::call(
                1,
                SHARE_ADD,
                Some(json!({"device": a_device.to_string(), "root": shared.path().as_os_str().as_bytes(), "name": "Photos"})),
            ))
            .await
            .unwrap();
        let local = a_directory.path().join("photos");
        fs::create_dir(&local).unwrap();
        let mut mac = input(a_directory.path(), "Mac");
        mac["left_root"] = json!(local.as_os_str().as_bytes());
        mac["right_root"] =
            json!(format!("peer://{b_device}/{}", share["id"].as_str().unwrap()).into_bytes());
        let created = a
            .handle(Request::call(2, PAIR_CREATE, Some(mac)))
            .await
            .unwrap();

        let now = std::time::SystemTime::now();
        b.safe_mode.judge(&[now, now, now], now);
        let key = json!({"id": created["id"]});
        a.handle(Request::call(3, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let refused = settled(&a, &key).await;
        assert!(refused.to_string().contains("paused syncing"), "{refused}");
        assert!(!local.join("one.jpg").exists());

        b.safe_mode.leave();
        a.handle(Request::call(4, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&a, &key).await;
        assert_eq!(previewed["state"], "previewed", "{previewed}");
    }

    /// P5.2: a pair's side can be a folder another Mac shares; that Mac
    /// observes and writes it, archiving what syncs replace or remove.
    #[tokio::test]
    async fn a_folder_another_mac_shares_syncs_through_it() {
        let ((a_directory, a), (_b_directory, b), a_device, b_device) = paired_agents().await;
        let shared = tempfile::tempdir().unwrap();
        fs::create_dir(shared.path().join("album")).unwrap();
        fs::write(shared.path().join("album/one.jpg"), b"one").unwrap();
        fs::write(shared.path().join("two.jpg"), b"two").unwrap();
        tag(&shared.path().join("two.jpg"), b"red");
        let share = b
            .handle(Request::call(
                1,
                SHARE_ADD,
                Some(json!({"device": a_device.to_string(), "root": shared.path().as_os_str().as_bytes(), "name": "Photos"})),
            ))
            .await
            .unwrap();

        let local = a_directory.path().join("photos");
        fs::create_dir(&local).unwrap();
        let mut mac = input(a_directory.path(), "Mac");
        mac["left_root"] = json!(local.as_os_str().as_bytes());
        mac["right_root"] =
            json!(format!("peer://{b_device}/{}", share["id"].as_str().unwrap()).into_bytes());
        let created = a
            .handle(Request::call(2, PAIR_CREATE, Some(mac)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        a.handle(Request::call(3, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&a, &key).await;
        assert_eq!(previewed["state"], "previewed", "{previewed}");
        assert_eq!(previewed["preview"]["counts"]["copies"], 3, "{previewed}");
        assert!(
            previewed["preview"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["action"] == json!({"kind": "copy", "to": "left"}))
        );

        // The first sync copies B's folder to A through B.
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0, "review_token": previewed["preview"]["review_token"]});
        a.handle(Request::call(5, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        let ran = settled(&a, &key).await;
        assert_eq!(ran["result"]["failure_count"], 0, "{ran}");
        assert_eq!(ran["result"]["copied"], 3, "{ran}");
        assert_eq!(fs::read(local.join("album/one.jpg")).unwrap(), b"one");
        assert_eq!(fs::read(local.join("two.jpg")).unwrap(), b"two");
        // P5.4: extended attributes travel with the copy.
        assert_eq!(tag_of(&local.join("two.jpg")), Some(b"red".to_vec()));

        // Changes on A reach B's folder; a deletion is archived there.
        fs::write(local.join("three.jpg"), b"three").unwrap();
        tag(&local.join("three.jpg"), b"blue");
        fs::write(local.join("two.jpg"), b"two, edited").unwrap();
        fs::remove_file(local.join("album/one.jpg")).unwrap();
        a.handle(Request::call(6, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let reviewed = settled(&a, &key).await;
        assert_eq!(reviewed["preview"]["right"]["deletions"], 1, "{reviewed}");
        let again = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 1, "review_token": reviewed["preview"]["review_token"]});
        a.handle(Request::call(7, SYNC_RUN, Some(again)))
            .await
            .unwrap();
        let ran = settled(&a, &key).await;
        assert_eq!(ran["result"]["failure_count"], 0, "{ran}");
        assert_eq!(fs::read(shared.path().join("three.jpg")).unwrap(), b"three");
        assert_eq!(
            tag_of(&shared.path().join("three.jpg")),
            Some(b"blue".to_vec())
        );
        assert_eq!(
            fs::read(shared.path().join("two.jpg")).unwrap(),
            b"two, edited"
        );
        assert!(!shared.path().join("album/one.jpg").exists());
        let archive = shared
            .path()
            .join(".foldover/archive")
            .join(ran["result"]["archive"].as_str().unwrap());
        assert_eq!(fs::read(archive.join("album/one.jpg")).unwrap(), b"one");
        assert_eq!(fs::read(archive.join("two.jpg")).unwrap(), b"two");

        // A folder not shared with A is refused by B.
        let mut other = input(a_directory.path(), "Other");
        other["right_root"] = json!(format!("peer://{b_device}/{}", "ab".repeat(16)).into_bytes());
        let refused = a
            .handle(Request::call(4, PAIR_CREATE, Some(other)))
            .await
            .unwrap_err();
        assert!(
            refused.message().contains("not shared"),
            "{}",
            refused.message()
        );
    }

    /// Where a folder keeps what a broken-off copy of `data` received.
    fn partial_of(root: &Path, data: &[u8]) -> std::path::PathBuf {
        // The local endpoint's file content digest, for a file without a
        // resource fork.
        let mut content =
            blake3::Hasher::new_derive_key("ch.lkmc.foldover 2026-10-18 local file content v1");
        content.update(blake3::hash(data).as_bytes());
        content.update(&[0]);
        let hex: String = content
            .finalize()
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        root.join(".foldover/partial").join(hex)
    }

    /// P5.4: copies between Macs continue after what a broken-off copy
    /// kept, in either direction.
    #[tokio::test]
    async fn copies_between_macs_continue_from_what_was_kept() {
        const MIB: usize = 1024 * 1024;
        let ((a_directory, a), (_b_directory, b), a_device, b_device) = paired_agents().await;
        let shared = tempfile::tempdir().unwrap();
        let local = a_directory.path().join("videos");
        fs::create_dir(&local).unwrap();
        let pulled: Vec<u8> = (0..20 * MIB).map(|index| (index % 251) as u8).collect();
        let pushed: Vec<u8> = (0..20 * MIB).map(|index| (index % 241) as u8).collect();
        fs::write(shared.path().join("pulled.mov"), &pulled).unwrap();
        fs::write(local.join("pushed.mov"), &pushed).unwrap();
        let kept = [
            (partial_of(&local, &pulled), &pulled),
            (partial_of(shared.path(), &pushed), &pushed),
        ];
        for (partial, data) in &kept {
            fs::create_dir_all(partial.parent().unwrap()).unwrap();
            fs::write(partial, &data[..17 * MIB]).unwrap();
        }

        let share = b
            .handle(Request::call(
                1,
                SHARE_ADD,
                Some(json!({"device": a_device.to_string(), "root": shared.path().as_os_str().as_bytes(), "name": "Videos"})),
            ))
            .await
            .unwrap();
        let mut mac = input(a_directory.path(), "Videos");
        mac["left_root"] = json!(local.as_os_str().as_bytes());
        mac["right_root"] =
            json!(format!("peer://{b_device}/{}", share["id"].as_str().unwrap()).into_bytes());
        let created = a
            .handle(Request::call(2, PAIR_CREATE, Some(mac)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        a.handle(Request::call(3, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&a, &key).await;
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0, "review_token": previewed["preview"]["review_token"]});
        a.handle(Request::call(4, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        let ran = settled(&a, &key).await;
        assert_eq!(ran["result"]["copied"], 2, "{ran}");

        assert!(fs::read(local.join("pulled.mov")).unwrap() == pulled);
        assert!(fs::read(shared.path().join("pushed.mov")).unwrap() == pushed);
        // Each copy took up its kept part rather than starting over.
        for (partial, _) in &kept {
            assert!(!partial.exists(), "{partial:?} was not resumed");
        }
    }

    /// P5.3: a paired Mac reports changes in a folder it shares, so a
    /// pair with that folder runs when it changes.
    #[tokio::test]
    async fn changes_in_a_folder_another_mac_shares_are_reported() {
        let ((a_directory, a), (_b_directory, b), a_device, b_device) = paired_agents().await;
        let shared = tempfile::tempdir().unwrap();
        let share = b
            .handle(Request::call(
                1,
                SHARE_ADD,
                Some(json!({"device": a_device.to_string(), "root": shared.path().as_os_str().as_bytes(), "name": "Photos"})),
            ))
            .await
            .unwrap();
        let mut mac = input(a_directory.path(), "Mac");
        mac["right_root"] =
            json!(format!("peer://{b_device}/{}", share["id"].as_str().unwrap()).into_bytes());
        let created = a
            .handle(Request::call(2, PAIR_CREATE, Some(mac)))
            .await
            .unwrap();
        let pair = a.engine.lock().unwrap().pairs().unwrap()[0].clone();
        assert_eq!(pair.id().to_string(), created["id"]);

        let (reported, mut reports) = tokio::sync::mpsc::unbounded_channel();
        let mut watcher = foldover_engine::PairWatcher::new(move |id| {
            let _ = reported.send(id);
        })
        .unwrap();
        let reach = a.engine.lock().unwrap().reach();
        assert!(
            watcher
                .watch(std::slice::from_ref(&pair), &reach)
                .is_empty()
        );
        // Without the link, the folder cannot be watched and says so.
        let unwatched = foldover_engine::PairWatcher::new(|_| {}).unwrap().watch(
            std::slice::from_ref(&pair),
            &foldover_engine::Reach::default(),
        );
        assert_eq!(unwatched.len(), 1);

        // Changes keep being reported once B watches.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut index = 0;
        loop {
            fs::write(shared.path().join(format!("{index}.jpg")), b"new").unwrap();
            index += 1;
            match tokio::time::timeout(std::time::Duration::from_millis(1_500), reports.recv())
                .await
            {
                Ok(Some(id)) => {
                    assert_eq!(id, pair.id());
                    break;
                }
                _ => assert!(std::time::Instant::now() < deadline, "no change reported"),
            }
        }
    }

    /// CI: on macOS the agent's runtime waited at shutdown for a paired
    /// Mac's folder watch, which slept until its next heartbeat.
    #[test]
    fn shutting_down_does_not_wait_for_a_folder_watch() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let ((a_directory, a), (_b_directory, b), a_device, b_device) =
                paired_agents().await;
            let shared = tempfile::tempdir().unwrap();
            let share = b
                .handle(Request::call(
                    1,
                    SHARE_ADD,
                    Some(json!({"device": a_device.to_string(), "root": shared.path().as_os_str().as_bytes(), "name": "Photos"})),
                ))
                .await
                .unwrap();
            let mut mac = input(a_directory.path(), "Mac");
            mac["right_root"] =
                json!(format!("peer://{b_device}/{}", share["id"].as_str().unwrap()).into_bytes());
            a.handle(Request::call(2, PAIR_CREATE, Some(mac)))
                .await
                .unwrap();
            let pair = a.engine.lock().unwrap().pairs().unwrap()[0].clone();
            let mut watcher = foldover_engine::PairWatcher::new(|_| {}).unwrap();
            let reach = a.engine.lock().unwrap().reach();
            assert!(watcher.watch(std::slice::from_ref(&pair), &reach).is_empty());
            // B is now waiting for changes in its watch.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        });
        let (stopped, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(runtime);
            let _ = stopped.send(());
        });
        assert!(
            done.recv_timeout(std::time::Duration::from_secs(10))
                .is_ok(),
            "shutting down waited for the watch"
        );
    }

    /// Two agents pair over loopback; the pin survives a restart and
    /// revoking forgets it.
    #[tokio::test]
    async fn two_agents_pair_only_after_both_people_confirm() {
        let loopback = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        let (a_directory, a) = fixture();
        let (_b_directory, b) = fixture();
        // Each agent gets its own identity; the Keychain's is shared.
        let a_identity = foldover_engine::PeerIdentity::generate().unwrap();
        let a_secret = a_identity.to_secret_bytes().unwrap();
        let start = |service: &Service, identity| {
            let service = service.clone();
            async move {
                let link = peer::open(
                    &service.engine,
                    identity,
                    loopback,
                    foldover_engine::Presence::Unlisted,
                    &service.safe_mode,
                )
                .await
                .unwrap();
                assert!(service.peers.set(link).is_ok());
            }
        };
        start(&a, a_identity).await;
        start(&b, foldover_engine::PeerIdentity::generate().unwrap()).await;
        let call = |service: &Service, method: &'static str, params: Option<Value>| {
            let service = service.clone();
            async move { service.handle(Request::call(1, method, params)).await }
        };

        let b_status = call(&b, PEER_PAIRING_OPEN, Some(json!({"minutes": 5})))
            .await
            .unwrap();
        let window = b_status["pairing"].as_str().unwrap().to_owned();
        let a_device = call(&a, PEER_STATUS, None).await.unwrap()["device"].clone();
        let b_device = b_status["device"].clone();
        let shown = call(
            &a,
            PEER_PAIR,
            Some(json!({"device": b_device, "address": window})),
        )
        .await
        .unwrap();

        let mut waiting = Value::Null;
        for _ in 0..1_000 {
            waiting = call(&b, PEER_STATUS, None).await.unwrap()["pending"][0].clone();
            if !waiting.is_null() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(waiting["code"], shown["code"]);
        assert_eq!(waiting["device"], a_device);

        call(&a, PEER_CONFIRM, Some(json!({"device": b_device})))
            .await
            .unwrap();
        call(&b, PEER_CONFIRM, Some(json!({"device": a_device})))
            .await
            .unwrap();
        let mut devices = Value::Null;
        for _ in 0..1_000 {
            devices = call(&a, PEER_STATUS, None).await.unwrap()["devices"].clone();
            if devices
                .as_array()
                .is_some_and(|devices| !devices.is_empty())
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(devices[0]["device"], b_device);

        // B shares a folder with A only; A sees it by asking B.
        let photos = tempfile::tempdir().unwrap();
        let root = photos.path().as_os_str().as_bytes().to_vec();
        let shared = call(
            &b,
            SHARE_ADD,
            Some(json!({"device": a_device, "root": root, "name": " Photos "})),
        )
        .await
        .unwrap();
        assert_eq!(shared["name"], "Photos");
        let stranger = "ab".repeat(32);
        let refused = call(
            &b,
            SHARE_ADD,
            Some(json!({"device": stranger, "root": root, "name": "Photos"})),
        )
        .await
        .unwrap_err();
        assert_eq!(refused.code(), PAIR_NOT_FOUND);
        let b_link = b.peers.get().unwrap();
        a.peers.get().unwrap().reach(
            b_device.as_str().unwrap().parse().unwrap(),
            b_link.address().unwrap(),
        );
        let offered = call(&a, PEER_SHARES, Some(json!({"device": b_device})))
            .await
            .unwrap();
        assert_eq!(
            offered["shares"],
            json!([{"id": shared["id"], "name": "Photos"}])
        );

        // Forgetting A ends what B shared with it.
        call(&b, PEER_REVOKE, Some(json!({"device": a_device})))
            .await
            .unwrap();
        let listed = call(&b, SHARE_LIST, None).await.unwrap();
        assert_eq!(listed["shares"], json!([]));

        // A restarted agent still knows the device.
        drop(a);
        let engine =
            Engine::open(&StateLocation::Directory(a_directory.path().join("state"))).unwrap();
        let a = Service::new(engine);
        start(
            &a,
            foldover_engine::PeerIdentity::from_secret_bytes(&a_secret).unwrap(),
        )
        .await;
        let status = call(&a, PEER_STATUS, None).await.unwrap();
        assert_eq!(status["device"], a_device);
        assert_eq!(status["devices"][0]["device"], b_device);

        let revoked = call(&a, PEER_REVOKE, Some(json!({"device": b_device})))
            .await
            .unwrap();
        assert_eq!(revoked["devices"], json!([]));
        let unknown = call(&a, PEER_CONFIRM, Some(json!({"device": b_device})))
            .await
            .unwrap_err();
        assert_eq!(unknown.code(), INVALID_PARAMS);
    }

    #[tokio::test]
    async fn scheduled_runs_wait_for_a_missing_folder_without_failing() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Disk");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);

        // Unmounting the disk removes its mount point.
        let right = directory.path().join("Disk-right");
        let unmounted = directory.path().join("unmounted");
        fs::rename(&right, &unmounted).unwrap();
        assert!(service.run_due(at(61)).is_empty());
        probes_idle(&service).await;
        let status = service
            .handle(Request::call(3, SYNC_STATUS, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(status, json!({"state": "waiting", "side": "right"}));

        fs::rename(&unmounted, &right).unwrap();
        // A missing folder is rechecked a cadence after its result was
        // first seen, not every tick.
        assert!(service.run_due(at(66)).is_empty());
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(
            run_due_started(&service, at(66 + crate::schedule::PROBE.as_secs())).await,
            [id]
        );
        assert_eq!(settled(&service, &key).await["state"], "finished");
        let history = service
            .handle(Request::call(4, HISTORY_LIST, Some(key)))
            .await
            .unwrap();
        assert_eq!(history["runs"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_missing_folder_is_probed_again_on_a_cadence_not_every_tick() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Away");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;

        let probes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        service.scheduler.set_probe({
            let probes = std::sync::Arc::clone(&probes);
            move |_, _| {
                probes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(Side::Left)
            }
        });
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);

        assert!(service.run_due(at(61)).is_empty());
        probes_idle(&service).await;
        assert_eq!(probes.load(std::sync::atomic::Ordering::SeqCst), 1);
        // The result is stamped when the next tick first sees it, so the
        // cadence counts from there, not from dispatch.
        assert!(service.run_due(at(66)).is_empty());
        assert!(service.run_due(at(90)).is_empty());
        assert_eq!(probes.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            service
                .run_due(at(66 + crate::schedule::PROBE.as_secs()))
                .is_empty()
        );
        probes_idle(&service).await;
        assert_eq!(probes.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_parked_folder_check_does_not_hold_another_pair() {
        let (directory, service) = fixture();
        let mut ids = Vec::new();
        for name in ["Parked", "Ready"] {
            let mut input = input(directory.path(), name);
            input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
            let created = service
                .handle(Request::call(1, PAIR_CREATE, Some(input)))
                .await
                .unwrap();
            let key = json!({"id": created["id"]});
            first_sync(&service, &key).await;
            ids.push(created["id"].as_str().unwrap().parse::<PairId>().unwrap());
        }
        let (parked_id, ready_id) = (ids[0], ids[1]);

        let entered = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let release =
            std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        service.scheduler.set_probe({
            let entered = std::sync::Arc::clone(&entered);
            let release = std::sync::Arc::clone(&release);
            move |pair, _| {
                if pair.id() != parked_id {
                    return None;
                }
                entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // Park until released, like a server that never answers.
                let (lock, changed) = &*release;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = changed.wait(released).unwrap();
                }
                Some(Side::Left)
            }
        });
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);

        assert!(service.run_due(at(61)).is_empty());
        // Wait until the first pair's check is parked on the blocking pool.
        for _ in 0..3_000 {
            if entered.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(entered.load(std::sync::atomic::Ordering::SeqCst), 1);

        // The other pair schedules while the first's check is parked.
        let mut started = Vec::new();
        for _ in 0..3_000 {
            started = service.run_due(at(62));
            if !started.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(started, [ready_id]);
        assert_eq!(entered.load(std::sync::atomic::Ordering::SeqCst), 1);
        let key = json!({"id": ready_id.to_string()});
        assert_eq!(settled(&service, &key).await["state"], "finished");

        // The parked check ran once; releasing it shows the missing side.
        let (lock, changed) = &*release;
        *lock.lock().unwrap() = true;
        changed.notify_all();
        probes_idle(&service).await;
        let status = service
            .handle(Request::call(
                3,
                SYNC_STATUS,
                Some(json!({"id": parked_id.to_string()})),
            ))
            .await
            .unwrap();
        assert_eq!(status, json!({"state": "waiting", "side": "left"}));
    }

    #[tokio::test]
    async fn a_slow_folder_check_still_starts_the_pair_once_it_lands() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Slow");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        let id = created["id"].as_str().unwrap().parse::<PairId>().unwrap();

        let entered = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let release =
            std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        service.scheduler.set_probe({
            let entered = std::sync::Arc::clone(&entered);
            let release = std::sync::Arc::clone(&release);
            move |_, _| {
                entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let (lock, changed) = &*release;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = changed.wait(released).unwrap();
                }
                None
            }
        });
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);

        assert!(service.run_due(at(61)).is_empty());
        for _ in 0..3_000 {
            if entered.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // Between pool queueing and a slow server the result lands over a
        // cadence after its tick — it must still count, not be born stale.
        let (lock, changed) = &*release;
        *lock.lock().unwrap() = true;
        changed.notify_all();
        probes_idle(&service).await;

        let started =
            service.run_due(at(61) + crate::schedule::PROBE + std::time::Duration::from_secs(5));
        assert_eq!(started, [id]);
        assert_eq!(entered.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn keeping_both_saves_folder_b_beside_folder_a() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Both")),
            ))
            .await
            .unwrap();
        let (left, right) = (
            directory.path().join("Both-left"),
            directory.path().join("Both-right"),
        );
        let key = json!({"id": created["id"]});
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        fs::write(left.join("text.md"), b"base").unwrap();
        first_sync(&service, &key).await;
        fs::write(left.join("text.md"), b"left").unwrap();
        fs::write(right.join("text.md"), b"right").unwrap();
        service
            .handle(Request::call(3, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&service, &key).await;

        let both = json!({"id": created["id"], "path": b"text.md", "keep": "both", "review_token": previewed["preview"]["review_token"]});
        service
            .handle(Request::call(4, SYNC_RESOLVE, Some(both)))
            .await
            .unwrap();
        service
            .handle(Request::call(5, SYNC_RUN, Some(run)))
            .await
            .unwrap();
        let finished = settled(&service, &key).await;
        assert_eq!(finished["result"]["copied"], 2, "{finished}");

        for folder in [&left, &right] {
            assert_eq!(fs::read(folder.join("text.md")).unwrap(), b"left");
            let copies: Vec<_> = fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name.starts_with("text (from Folder B, "))
                .collect();
            assert_eq!(copies.len(), 1, "{copies:?}");
            assert_eq!(fs::read(folder.join(&copies[0])).unwrap(), b"right");
        }
    }

    #[tokio::test]
    async fn every_previewed_item_can_be_paged_by_kind() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Many")),
            ))
            .await
            .unwrap();
        let left = directory.path().join("Many-left");
        for index in 0..150 {
            fs::write(left.join(format!("file{index:03}")), b"x").unwrap();
        }
        let key = json!({"id": created["id"]});
        let query = |token: &Value, after: Value, kind: Value| json!({"id": created["id"], "after": after, "kind": kind, "review_token": token});
        assert_eq!(
            service
                .handle(Request::call(
                    2,
                    SYNC_ITEMS,
                    Some(query(&Value::Null, Value::Null, Value::Null))
                ))
                .await
                .unwrap_err()
                .code(),
            foldover_proto::local::PREVIEW_REQUIRED
        );
        service
            .handle(Request::call(3, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&service, &key).await;
        let token = previewed["preview"]["review_token"].clone();

        // Paging without the held preview's token is refused.
        assert_eq!(
            service
                .handle(Request::call(
                    3,
                    SYNC_ITEMS,
                    Some(json!({"id": created["id"], "after": null, "kind": null}))
                ))
                .await
                .unwrap_err()
                .code(),
            foldover_proto::local::PREVIEW_REQUIRED
        );

        let first = service
            .handle(Request::call(
                4,
                SYNC_ITEMS,
                Some(query(&token, Value::Null, json!("copy"))),
            ))
            .await
            .unwrap();
        let items = first["items"].as_array().unwrap();
        assert_eq!((items.len(), first["more"].clone()), (100, json!(true)));
        let last = items[99]["path"].clone();
        let rest = service
            .handle(Request::call(
                5,
                SYNC_ITEMS,
                Some(query(&token, last, Value::Null)),
            ))
            .await
            .unwrap();
        assert_eq!(rest["items"].as_array().unwrap().len(), 50);
        assert_eq!(rest["more"], false);
        assert_eq!(rest["items"][49]["path"], json!(b"file149"));
        let archives = service
            .handle(Request::call(
                6,
                SYNC_ITEMS,
                Some(query(&token, Value::Null, json!("archive"))),
            ))
            .await
            .unwrap();
        assert_eq!(archives, json!({"items": [], "more": false}));

        // A newer preview of a changed plan replaces the held plan; the
        // old token pages nothing anymore.
        fs::write(left.join("file150"), b"x").unwrap();
        service
            .handle(Request::call(7, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        settled(&service, &key).await;
        assert_eq!(
            service
                .handle(Request::call(
                    8,
                    SYNC_ITEMS,
                    Some(query(&token, Value::Null, Value::Null))
                ))
                .await
                .unwrap_err()
                .code(),
            foldover_proto::local::PREVIEW_REQUIRED
        );
    }

    #[tokio::test]
    async fn a_pause_holds_automatic_syncs_until_resumed() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Paused");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        let at = |seconds| service.scheduler.started() + std::time::Duration::from_secs(seconds);

        let invalid = service
            .handle(Request::call(
                3,
                AUTOMATION_PAUSE,
                Some(json!({"minutes": 0})),
            ))
            .await
            .unwrap_err();
        assert_eq!(invalid.code(), INVALID_PARAMS);
        let paused = service
            .handle(Request::call(
                4,
                AUTOMATION_PAUSE,
                Some(json!({"minutes": null})),
            ))
            .await
            .unwrap();
        assert_eq!(paused["paused"], true);
        assert_eq!(paused["until_ms"], Value::Null);
        assert_eq!(paused["low_power"], "pause");
        assert!(matches!(
            paused["held_by"].as_str(),
            None | Some("lowPowerMode" | "expensiveNetwork" | "constrainedNetwork")
        ));
        assert!(service.run_due(at(61)).is_empty());

        let resumed = service
            .handle(Request::call(5, AUTOMATION_RESUME, None))
            .await
            .unwrap();
        assert_eq!(resumed["paused"], false);
        assert_eq!(run_due_started(&service, at(62)).await.len(), 1);
        settled(&service, &key).await;

        let timed = service
            .handle(Request::call(
                6,
                AUTOMATION_PAUSE,
                Some(json!({"minutes": 30})),
            ))
            .await
            .unwrap();
        assert!(timed["until_ms"].as_u64().is_some());
        assert_eq!(
            service
                .handle(Request::call(7, AUTOMATION_STATUS, None))
                .await
                .unwrap(),
            timed
        );
    }

    /// A paused pair waits like a held one: its schedule keeps, other
    /// pairs and manual syncs run, a manual sync does not lift the pause,
    /// and the pair runs once resumed. Pausing keeps the revision.
    #[tokio::test]
    async fn a_paused_pair_waits_until_resumed() {
        let (directory, service) = fixture();
        let normal = Environment {
            power: PowerMode::Normal,
            network: Some(NetworkCost::Unrestricted),
        };
        let mut created = Vec::new();
        for name in ["Paused", "Running"] {
            let mut input = input(directory.path(), name);
            input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
            let pair = service
                .handle(Request::call(1, PAIR_CREATE, Some(input)))
                .await
                .unwrap();
            assert_eq!(pair["paused"], false);
            first_sync(&service, &json!({"id": pair["id"]})).await;
            created.push(pair);
        }
        let ids: Vec<PairId> = created
            .iter()
            .map(|pair| pair["id"].as_str().unwrap().parse().unwrap())
            .collect();
        let key = json!({"id": created[0]["id"]});
        let at = |seconds| service.scheduler.started() + std::time::Duration::from_secs(seconds);

        let paused = service
            .handle(Request::call(2, PAIR_PAUSE, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(paused["paused"], true);
        assert_eq!(paused["revision"], created[0]["revision"]);
        let listed = service
            .handle(Request::call(3, PAIR_LIST, None))
            .await
            .unwrap();
        let mut flags: Vec<_> = listed["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| {
                (
                    pair["configuration"]["name"].clone(),
                    pair["paused"].clone(),
                )
            })
            .collect();
        // Pages are ordered by ID.
        flags.sort_by_key(|(name, _)| name.to_string());
        assert_eq!(
            flags,
            [
                (json!("Paused"), json!(true)),
                (json!("Running"), json!(false))
            ]
        );
        assert_eq!(run_due_started_in(&service, at(61), normal).await, [ids[1]]);
        settled(&service, &json!({"id": created[1]["id"]})).await;

        // A manual sync runs and leaves the pause in place.
        service
            .handle(Request::call(4, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        settled(&service, &key).await;
        assert_eq!(
            service
                .handle(Request::call(5, PAIR_GET, Some(key.clone())))
                .await
                .unwrap()["paused"],
            true
        );
        assert!(
            service
                .run_due_in(at(122), normal)
                .iter()
                .all(|id| *id != ids[0])
        );

        let resumed = service
            .handle(Request::call(6, PAIR_RESUME, Some(key.clone())))
            .await
            .unwrap();
        assert_eq!(resumed["paused"], false);
        assert!(
            run_due_started_in(&service, at(183), normal)
                .await
                .contains(&ids[0])
        );
        settled(&service, &key).await;

        let missing = json!({"id": "01010101010101010101010101010101"});
        for method in [PAIR_PAUSE, PAIR_RESUME] {
            assert_eq!(
                service
                    .handle(Request::call(7, method, Some(missing.clone())))
                    .await
                    .unwrap_err()
                    .code(),
                PAIR_NOT_FOUND
            );
        }
    }

    /// ADR 0053: removal answers without deleting the pair's rows, which
    /// held the engine for seconds on a million-file pair; the purge
    /// deletes them afterwards.
    #[tokio::test]
    async fn removal_leaves_the_rows_to_the_purge() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Removed");
        std::fs::write(directory.path().join("Removed-left/kept.txt"), b"kept").unwrap();
        let pair = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": pair["id"]});
        first_sync(&service, &key).await;
        let pending =
            |service: &Service| service.engine.lock().unwrap().removals_pending().unwrap();

        service
            .handle(Request::call(
                2,
                PAIR_REMOVE,
                Some(json!({"id": pair["id"], "revision": pair["revision"]})),
            ))
            .await
            .unwrap();
        for method in [PAIR_GET, SYNC_PREVIEW, PAIR_PAUSE] {
            assert_eq!(
                service
                    .handle(Request::call(3, method, Some(key.clone())))
                    .await
                    .unwrap_err()
                    .code(),
                PAIR_NOT_FOUND,
                "{method}"
            );
        }
        assert!(pending(&service));

        // The task the agent starts deletes them.
        service.start_purge();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while pending(&service) {
            assert!(std::time::Instant::now() < deadline, "the purge must run");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// The purge task the agent starts wakes for a removal made after
    /// its first pass, so a wake is never lost.
    #[tokio::test]
    async fn a_removal_wakes_the_running_purge() {
        let (directory, service) = fixture();
        service.start_purge();
        let pending =
            |service: &Service| service.engine.lock().unwrap().removals_pending().unwrap();
        for name in ["First", "Second"] {
            let pair = service
                .handle(Request::call(
                    1,
                    PAIR_CREATE,
                    Some(input(directory.path(), name)),
                ))
                .await
                .unwrap();
            service
                .handle(Request::call(
                    2,
                    PAIR_REMOVE,
                    Some(json!({"id": pair["id"], "revision": pair["revision"]})),
                ))
                .await
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while pending(&service) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{name}: the purge must wake"
                );
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    }

    /// PLAN.md §3.5: an environment hold keeps a due pair waiting
    /// without consuming its schedule; the pair runs once it lifts.
    /// Manual starts and the pause are untouched.
    #[tokio::test]
    async fn the_environment_holds_automatic_syncs() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Held");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);
        let normal = Environment {
            power: PowerMode::Normal,
            network: Some(NetworkCost::Unrestricted),
        };
        let low_power = Environment {
            power: PowerMode::LowPower,
            network: Some(NetworkCost::Unrestricted),
        };
        let constrained = Environment {
            power: PowerMode::Normal,
            network: Some(NetworkCost::Constrained),
        };

        // A local pair waits for Low Power Mode, not for the network.
        assert!(service.run_due_in(at(61), low_power).is_empty());
        assert_eq!(
            run_due_started_in(&service, at(62), constrained).await,
            [id]
        );
        settled(&service, &key).await;

        // Opting in releases the low-power hold.
        let status = service
            .handle(Request::call(
                2,
                AUTOMATION_SETTINGS,
                Some(json!({"low_power": "run"})),
            ))
            .await
            .unwrap();
        assert_eq!(status["low_power"], "run");
        assert_eq!(run_due_started_in(&service, at(123), low_power).await, [id]);
        settled(&service, &key).await;

        // A local root Foldover mounted makes the pair wait on a
        // constrained network; it runs when the hold lifts.
        let revision = service
            .handle(Request::call(
                3,
                PAIR_GET,
                Some(json!({"id": created["id"]})),
            ))
            .await
            .unwrap()["revision"]
            .as_u64()
            .unwrap();
        service
            .engine
            .lock()
            .unwrap()
            .record_mounts(
                id,
                revision,
                &MountSources {
                    left: Some("smb://nas/photos".into()),
                    right: None,
                },
            )
            .unwrap();
        assert!(service.run_due_in(at(200), constrained).is_empty());
        assert_eq!(run_due_started_in(&service, at(201), normal).await, [id]);
        settled(&service, &key).await;
    }

    #[tokio::test]
    async fn automation_settings_round_trip_through_the_status() {
        let (_directory, service) = fixture();
        let status = service
            .handle(Request::call(1, AUTOMATION_STATUS, None))
            .await
            .unwrap();
        assert_eq!(status["low_power"], "pause");

        for params in [
            json!({}),
            json!({"low_power": "sometimes"}),
            json!({"low_power": "run", "extra": 1}),
        ] {
            assert_eq!(
                service
                    .handle(Request::call(2, AUTOMATION_SETTINGS, Some(params)))
                    .await
                    .unwrap_err()
                    .code(),
                INVALID_PARAMS
            );
        }
        assert_eq!(status["low_power"], "pause");

        let set = service
            .handle(Request::call(
                3,
                AUTOMATION_SETTINGS,
                Some(json!({"low_power": "run"})),
            ))
            .await
            .unwrap();
        assert_eq!(set["low_power"], "run");
        assert_eq!(
            service
                .handle(Request::call(4, AUTOMATION_STATUS, None))
                .await
                .unwrap()["low_power"],
            "run"
        );
    }

    /// ADR 0054: automatic syncs run gently unless the person chooses full
    /// effort; each setting changes only itself.
    #[tokio::test]
    async fn automatic_effort_defaults_to_gentle_and_changes_alone() {
        let (_directory, service) = fixture();
        let status = service
            .handle(Request::call(1, AUTOMATION_STATUS, None))
            .await
            .unwrap();
        assert_eq!(status["effort"], "gentle");

        for params in [json!({"effort": "fast"}), json!({"effort": null})] {
            assert_eq!(
                service
                    .handle(Request::call(2, AUTOMATION_SETTINGS, Some(params)))
                    .await
                    .unwrap_err()
                    .code(),
                INVALID_PARAMS
            );
        }

        let set = service
            .handle(Request::call(
                3,
                AUTOMATION_SETTINGS,
                Some(json!({"effort": "full"})),
            ))
            .await
            .unwrap();
        assert_eq!(
            (&set["effort"], &set["low_power"]),
            (&json!("full"), &json!("pause"))
        );
        let set = service
            .handle(Request::call(
                4,
                AUTOMATION_SETTINGS,
                Some(json!({"low_power": "run"})),
            ))
            .await
            .unwrap();
        assert_eq!(
            (&set["effort"], &set["low_power"]),
            (&json!("full"), &json!("run"))
        );
        let set = service
            .handle(Request::call(
                5,
                AUTOMATION_SETTINGS,
                Some(json!({"low_power": "pause", "effort": "gentle"})),
            ))
            .await
            .unwrap();
        assert_eq!(
            (&set["effort"], &set["low_power"]),
            (&json!("gentle"), &json!("pause"))
        );
    }

    /// Two pairs on a one-minute schedule, each synced once by hand.
    async fn two_scheduled_pairs(directory: &Path, service: &Service) -> [PairId; 2] {
        let mut ids = Vec::new();
        for name in ["First", "Second"] {
            let mut input = input(directory, name);
            input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
            let pair = service
                .handle(Request::call(1, PAIR_CREATE, Some(input)))
                .await
                .unwrap();
            first_sync(service, &json!({"id": pair["id"]})).await;
            ids.push(pair["id"].as_str().unwrap().parse().unwrap());
        }
        ids.try_into().unwrap()
    }

    async fn job_reached(reached: std::sync::mpsc::Receiver<()>) {
        tokio::task::spawn_blocking(move || {
            reached
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the gated job to reach the gate within 10s")
        })
        .await
        .unwrap();
    }

    /// ADR 0054: gentle automatic syncs start one at a time, and the pair
    /// that waited goes next.
    #[tokio::test]
    async fn gentle_automatic_syncs_start_one_at_a_time_and_take_turns() {
        let (directory, service) = fixture();
        let ids = two_scheduled_pairs(directory.path(), &service).await;
        let at = |seconds| service.scheduler.started() + std::time::Duration::from_secs(seconds);
        let key = |id: PairId| json!({"id": id.to_string()});

        let (reached, release) = service.jobs.gate_job();
        let first = run_due_started(&service, at(61)).await;
        assert_eq!(first.len(), 1, "{first:?}");
        job_reached(reached).await;
        // Both are due, but one is still syncing.
        assert!(service.run_due(at(62)).is_empty());
        release.send(()).unwrap();
        settled(&service, &key(first[0])).await;

        // Both are due again: the pair that waited goes first, whatever
        // the catalog order.
        let other = if first[0] == ids[0] { ids[1] } else { ids[0] };
        assert_eq!(run_due_started(&service, at(122)).await, [other]);
        settled(&service, &key(other)).await;
    }

    /// The pair whose turn it is keeps it while its folders are checked,
    /// even when another due pair's check is fresher.
    #[tokio::test]
    async fn the_waiting_pair_keeps_its_turn_while_its_folders_are_checked() {
        let (directory, service) = fixture();
        let ids = two_scheduled_pairs(directory.path(), &service).await;
        let at = |seconds| service.scheduler.started() + std::time::Duration::from_secs(seconds);
        let key = |id: PairId| json!({"id": id.to_string()});

        let first = run_due_started(&service, at(61)).await;
        assert_eq!(first.len(), 1, "{first:?}");
        settled(&service, &key(first[0])).await;
        let other = if first[0] == ids[0] { ids[1] } else { ids[0] };

        // Both are due; only the pair that ran has fresh folder checks.
        service.scheduler.checked(first[0]);
        assert!(service.run_due(at(122)).is_empty());
        probes_idle(&service).await;
        assert_eq!(service.run_due(at(122)), [other]);
        settled(&service, &key(other)).await;
    }

    /// A gentle automatic sync also waits for one a person started.
    #[tokio::test]
    async fn a_gentle_automatic_sync_waits_for_a_manual_one() {
        let (directory, service) = fixture();
        let ids = two_scheduled_pairs(directory.path(), &service).await;
        let at = |seconds| service.scheduler.started() + std::time::Duration::from_secs(seconds);
        let key = |id: PairId| json!({"id": id.to_string()});

        let (reached, release) = service.jobs.gate_job();
        service
            .handle(Request::call(2, SYNC_PREVIEW, Some(key(ids[0]))))
            .await
            .unwrap();
        job_reached(reached).await;
        assert!(run_due_started(&service, at(61)).await.is_empty());
        release.send(()).unwrap();
        settled(&service, &key(ids[0])).await;

        // Hold the one that starts: were it to finish between the
        // helper's two ticks, the second would rightly start the other.
        let (reached, release) = service.jobs.gate_job();
        let started = run_due_started(&service, at(62)).await;
        assert_eq!(started.len(), 1, "{started:?}");
        job_reached(reached).await;
        release.send(()).unwrap();
        settled(&service, &key(started[0])).await;
    }

    /// Full effort keeps the old behavior: every due pair starts at once.
    #[tokio::test]
    async fn full_effort_starts_every_due_pair_together() {
        let (directory, service) = fixture();
        let ids = two_scheduled_pairs(directory.path(), &service).await;
        service
            .handle(Request::call(
                2,
                AUTOMATION_SETTINGS,
                Some(json!({"effort": "full"})),
            ))
            .await
            .unwrap();
        let at = |seconds| service.scheduler.started() + std::time::Duration::from_secs(seconds);

        let mut started = run_due_started(&service, at(61)).await;
        started.sort();
        let mut expected = ids.to_vec();
        expected.sort();
        assert_eq!(started, expected);
        for id in ids {
            settled(&service, &json!({"id": id.to_string()})).await;
        }
    }

    /// ADR 0054: the hourly check counts from when the last run ended, so
    /// a run longer than an hour is not followed at once by another.
    #[tokio::test]
    async fn the_hourly_check_counts_from_the_end_of_the_last_run() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Long");
        input["options"]["schedule"] = json!({"kind": "onChange"});
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        service.scheduler.set_away(|_, _, _| false);
        let at = |seconds| service.scheduler.started() + std::time::Duration::from_secs(seconds);
        assert!(service.run_due(at(10)).is_empty());
        caught_up(&service).await;

        let (reached, release) = service.jobs.gate_job();
        assert_eq!(run_due_started(&service, at(3_600)).await, [id]);
        job_reached(reached).await;
        // Still running two hours on.
        assert!(service.run_due(at(3_600 + 7_200)).is_empty());
        release.send(()).unwrap();
        settled(&service, &key).await;

        assert!(
            run_due_started(&service, at(3_600 + 7_205))
                .await
                .is_empty()
        );
        assert_eq!(
            run_due_started(&service, at(3_600 + 7_200 + 3_600)).await,
            [id]
        );
        settled(&service, &key).await;
    }

    fn sync_preview() -> SyncPreview {
        let deletions = || SyncDeletions {
            deletions: 0,
            paths: 0,
            needs_approval: false,
        };
        SyncPreview {
            items: Vec::new(),
            counts: SyncCounts::default(),
            left: deletions(),
            right: deletions(),
            review_token: "ab".repeat(32),
            pair_revision: 1,
            failures: Vec::new(),
            failure_count: 0,
        }
    }

    fn sync_finished(completion: Completion) -> SyncStatus {
        SyncStatus::Finished {
            result: SyncResult {
                cancelled: completion == Completion::Cancelled,
                moved: 0,
                copied: 0,
                updated: 0,
                archived: 0,
                recovered: 0,
                archived_in: foldover_proto::local::SideCounts::default(),
                conflicts: 0,
                failures: Vec::new(),
                failure_count: 0,
                archive: String::new(),
            },
        }
    }

    #[tokio::test]
    async fn unattended_runs_preserve_human_decision_and_working_states() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Docs");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        fs::write(directory.path().join("Docs-left/file"), b"data").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);

        // States requiring a person's decision, plus active work, are never
        // replaced by the scheduler.
        for status in [
            SyncStatus::NeedsApproval {
                preview: sync_preview(),
            },
            SyncStatus::Undone {
                result: UndoResult {
                    cancelled: false,
                    removed: 0,
                    restored: 0,
                    beside: 0,
                    not_undone: Vec::new(),
                    not_undone_count: 0,
                    archived_in: foldover_proto::local::SideCounts::default(),
                    archive: String::new(),
                },
            },
            SyncStatus::Working {
                job: SyncJob::Run,
                cancelling: false,
                progress: SyncProgress::default(),
                pair: pair_context(&service, id),
            },
        ] {
            service.jobs.force_status(id, status.clone());
            assert!(service.run_due(at(120)).is_empty(), "{status:?}");
            assert_eq!(service.jobs.status(id), status);
        }

        // A folder another run kept busy needs nobody: the schedule tries
        // again when it next comes due (ADR 0032).
        service
            .jobs
            .force_busy_failure(id, "Studio is syncing this folder");
        assert_eq!(run_due_started(&service, at(120)).await, [id]);
        settled(&service, &key).await;

        // Finished runs, cancelled or not, keep the schedule recurring.
        for (completion, later) in [(Completion::Finished, 240), (Completion::Cancelled, 360)] {
            service.jobs.force_status(id, sync_finished(completion));
            assert_eq!(
                run_due_started(&service, at(later)).await,
                [id],
                "{completion:?}"
            );
            settled(&service, &key).await;
        }
    }

    #[tokio::test]
    async fn a_stopped_unattended_run_stays_until_a_person_syncs() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Notes");
        input["options"]["schedule"] = json!({"kind": "every", "minutes": 1});
        let left = directory.path().join("Notes-left");
        fs::write(left.join("file"), b"data").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();
        let key = json!({"id": created["id"]});
        first_sync(&service, &key).await;
        fs::remove_file(left.join("file")).unwrap();
        let start = service.scheduler.started();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);

        // Deleting one entry out of one exceeds the unattended fuse (ADR 0013).
        assert_eq!(run_due_started(&service, at(61)).await, [id]);
        let stopped = settled(&service, &key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");

        // ADR 0022: the stop waits for a person; it is not retried or replaced.
        for later in [122, 600] {
            assert!(service.run_due(at(later)).is_empty());
            assert!(matches!(
                service.jobs.status(id),
                SyncStatus::NeedsApproval { .. }
            ));
        }

        // A person's run releases the latch and the schedule resumes; the
        // approval echoes the stopped preview's token.
        let approved = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 10, "review_token": stopped["preview"]["review_token"]});
        service
            .handle(Request::call(3, SYNC_RUN, Some(approved)))
            .await
            .unwrap();
        assert_eq!(settled(&service, &key).await["state"], "finished");
        assert_eq!(run_due_started(&service, at(661)).await, [id]);
        settled(&service, &key).await;
    }

    #[tokio::test]
    async fn a_first_mirror_run_on_a_nonempty_target_waits_for_review() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Photos");
        input["options"]["review_policy"] = json!("required");
        input["mode"] = json!({"kind": "mirror", "source": "left"});
        let right = directory.path().join("Photos-right");
        fs::write(right.join("extra"), b"keep me").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let run = |right_deletions| json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": right_deletions});

        // Opt-in review protects this non-empty target even below the
        // removal fuse. Nothing may be archived yet.
        service
            .handle(Request::call(2, SYNC_RUN, Some(run(0))))
            .await
            .unwrap();
        let stopped = settled_slow(&service, &key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");
        assert_eq!(stopped["preview"]["right"]["deletions"], 1);
        assert_eq!(fs::read(right.join("extra")).unwrap(), b"keep me");
        assert!(!right.join(".foldover/archive").exists());

        // Approving the held, reviewed result runs it; the token names the
        // preview the approval was read from.
        let mut approved = run(1);
        approved["review_token"] = stopped["preview"]["review_token"].clone();
        service
            .handle(Request::call(3, SYNC_RUN, Some(approved)))
            .await
            .unwrap();
        let finished = settled_slow(&service, &key).await;
        assert_eq!(finished["state"], "finished", "{finished}");
        assert_eq!(finished["result"]["archived"], 1);
        assert!(!right.join("extra").exists());
        assert!(right.join(".foldover/archive").exists());
    }

    #[tokio::test]
    async fn a_first_mirror_run_that_overwrites_target_content_waits_for_review() {
        let (directory, service) = fixture();
        let mut input = input(directory.path(), "Photos");
        input["options"]["review_policy"] = json!("required");
        input["mode"] = json!({"kind": "mirror", "source": "left"});
        let left = directory.path().join("Photos-left");
        let right = directory.path().join("Photos-right");
        fs::write(left.join("shared"), b"new").unwrap();
        fs::write(right.join("shared"), b"old").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});

        // Opt-in review applies even when the run only replaces content.
        service
            .handle(Request::call(2, SYNC_RUN, Some(run.clone())))
            .await
            .unwrap();
        let stopped = settled(&service, &key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");
        assert_eq!(fs::read(right.join("shared")).unwrap(), b"old");
        assert!(!right.join(".foldover/archive").exists());

        // A reviewed retry of the unchanged plan runs it; the token from
        // the presented preview is what makes it reviewed, even at 0/0.
        let mut reviewed = run.clone();
        reviewed["review_token"] = stopped["preview"]["review_token"].clone();
        service
            .handle(Request::call(3, SYNC_RUN, Some(reviewed)))
            .await
            .unwrap();
        let finished = settled(&service, &key).await;
        assert_eq!(finished["state"], "finished", "{finished}");
        assert_eq!(fs::read(right.join("shared")).unwrap(), b"new");
    }

    #[tokio::test]
    async fn an_approval_does_not_authorize_a_changed_deletion_set() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Docs");
        let left = directory.path().join("Docs-left");
        let right = directory.path().join("Docs-right");
        for index in 1..=102_u32 {
            fs::write(left.join(format!("file{index:03}")), b"data").unwrap();
        }
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let run = |right_deletions| json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": right_deletions});
        assert_eq!(first_sync_slow(&service, &key).await["state"], "finished");

        // The reviewed plan deletes file001..file051 from the right folder.
        for index in 1..=51_u32 {
            fs::remove_file(left.join(format!("file{index:03}"))).unwrap();
        }
        service
            .handle(Request::call(3, SYNC_RUN, Some(run(0))))
            .await
            .unwrap();
        let stopped = settled_slow(&service, &key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");
        assert_eq!(stopped["preview"]["right"]["deletions"], 51);

        // The same count now covers a different set: file052..file102.
        for index in 1..=51_u32 {
            fs::write(left.join(format!("file{index:03}")), b"data").unwrap();
            fs::remove_file(left.join(format!("file{:03}", index + 51))).unwrap();
        }
        let mut approved = run(51);
        approved["review_token"] = stopped["preview"]["review_token"].clone();
        service
            .handle(Request::call(4, SYNC_RUN, Some(approved)))
            .await
            .unwrap();
        let stopped = settled_slow(&service, &key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");
        // The unreviewed set must be untouched: nothing was archived.
        for index in 52..=102_u32 {
            assert_eq!(
                fs::read(right.join(format!("file{index:03}"))).unwrap(),
                b"data"
            );
        }
        assert!(!right.join(".foldover/archive").exists());
    }

    #[tokio::test]
    async fn an_approval_does_not_follow_a_newer_preview() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Docs");
        let left = directory.path().join("Docs-left");
        let right = directory.path().join("Docs-right");
        for index in 1..=102_u32 {
            fs::write(left.join(format!("file{index:03}")), b"data").unwrap();
        }
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let run = |right_deletions| json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": right_deletions});
        assert_eq!(first_sync_slow(&service, &key).await["state"], "finished");

        // The reviewed plan deletes file001..file051 from the right folder.
        for index in 1..=51_u32 {
            fs::remove_file(left.join(format!("file{index:03}"))).unwrap();
        }
        service
            .handle(Request::call(3, SYNC_RUN, Some(run(0))))
            .await
            .unwrap();
        let stopped = settled_slow(&service, &key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");
        assert_eq!(stopped["preview"]["right"]["deletions"], 51);

        // The same count now covers a different set: file052..file102.
        for index in 1..=51_u32 {
            fs::write(left.join(format!("file{index:03}")), b"data").unwrap();
            fs::remove_file(left.join(format!("file{:03}", index + 51))).unwrap();
        }
        // A second client's preview replaces the held plan with the new set.
        service
            .handle(Request::call(4, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled_slow(&service, &key).await;
        assert_eq!(previewed["state"], "previewed", "{previewed}");
        assert_eq!(previewed["preview"]["right"]["deletions"], 51);
        // Equal plans have one token; A and B differ, so each client's
        // token names the plan it actually reviewed.
        assert_ne!(
            previewed["preview"]["review_token"],
            stopped["preview"]["review_token"]
        );

        // The first client's approval names preview A: it must not follow
        // the newer preview it never saw, equal deletion counts or not.
        let mut approved = run(51);
        approved["review_token"] = stopped["preview"]["review_token"].clone();
        service
            .handle(Request::call(5, SYNC_RUN, Some(approved)))
            .await
            .unwrap();
        let stopped = settled_slow(&service, &key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");
        // The unreviewed set must be untouched: nothing was archived.
        for index in 52..=102_u32 {
            assert_eq!(
                fs::read(right.join(format!("file{index:03}"))).unwrap(),
                b"data"
            );
        }
        assert!(!right.join(".foldover/archive").exists());
    }

    #[tokio::test]
    async fn a_review_token_binds_to_its_pair_and_revision() {
        let (directory, service) = fixture();
        let first = input(directory.path(), "Docs");
        let second = input(directory.path(), "Other");
        let left = directory.path().join("Docs-left");
        for index in 1..=60_u32 {
            fs::write(left.join(format!("file{index:03}")), b"data").unwrap();
        }
        fs::write(directory.path().join("Other-left/file"), b"data").unwrap();
        let first_pair = service
            .handle(Request::call(1, PAIR_CREATE, Some(first.clone())))
            .await
            .unwrap();
        let second_pair = service
            .handle(Request::call(2, PAIR_CREATE, Some(second)))
            .await
            .unwrap();
        let first_key = json!({"id": first_pair["id"]});
        let second_key = json!({"id": second_pair["id"]});
        let run = |id: &Value, right_deletions: u64, token: &Value| json!({"id": id, "approved_left_deletions": 0, "approved_right_deletions": right_deletions, "review_token": token});
        first_sync(&service, &second_key).await;
        assert_eq!(
            first_sync_slow(&service, &first_key).await["state"],
            "finished"
        );

        // Deleting 51 of 60 trips the fuse; the stopped run's token names
        // exactly this pair's reviewed plan.
        for index in 1..=51_u32 {
            fs::remove_file(left.join(format!("file{index:03}"))).unwrap();
        }
        service
            .handle(Request::call(
                4,
                SYNC_RUN,
                Some(run(&first_pair["id"], 0, &Value::Null)),
            ))
            .await
            .unwrap();
        let stopped = settled_slow(&service, &first_key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");
        let token = stopped["preview"]["review_token"].clone();
        assert_eq!(token.as_str().unwrap().len(), 64);

        // The first pair's token is meaningless for the second pair.
        service
            .handle(Request::call(
                5,
                SYNC_RUN,
                Some(run(&second_pair["id"], 0, &token)),
            ))
            .await
            .unwrap();
        assert_eq!(
            settled(&service, &second_key).await["state"],
            "needsApproval"
        );
        assert_eq!(
            fs::read(directory.path().join("Other-right/file")).unwrap(),
            b"data"
        );

        // A configuration change makes the held preview obsolete: its token
        // commits to the revision, so the retry stops for a fresh review.
        let mut renamed = first.clone();
        renamed["name"] = json!("Renamed");
        service
            .handle(Request::call(
                6,
                PAIR_UPDATE,
                Some(json!({"id": first_pair["id"], "revision": 1, "configuration": renamed})),
            ))
            .await
            .unwrap();
        service
            .handle(Request::call(
                7,
                SYNC_RUN,
                Some(run(&first_pair["id"], 51, &token)),
            ))
            .await
            .unwrap();
        assert_eq!(
            settled_slow(&service, &first_key).await["state"],
            "needsApproval"
        );
        assert!(
            !directory
                .path()
                .join("Docs-right/.foldover/archive")
                .exists()
        );
    }

    #[tokio::test]
    async fn malformed_review_tokens_fail_before_any_job_or_page() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        for (method, params) in [
            (
                SYNC_RUN,
                json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 1, "review_token": "nothex"}),
            ),
            (
                SYNC_RUN,
                json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0, "review_token": "AB".repeat(32)}),
            ),
            (
                SYNC_RESOLVE,
                json!({"id": created["id"], "path": b"text", "keep": "left", "review_token": "00"}),
            ),
            (
                SYNC_ITEMS,
                json!({"id": created["id"], "review_token": &"0".repeat(63)}),
            ),
        ] {
            assert_eq!(
                service
                    .handle(Request::call(2, method, Some(params)))
                    .await
                    .unwrap_err()
                    .code(),
                INVALID_PARAMS,
                "{method}"
            );
        }
    }

    /// Copy a folder's files preserving mtimes, so a pair update can point
    /// a root at it while its entries keep the previewed versions.
    fn clone_root(source: &Path, target: &Path) {
        fs::create_dir(target).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                continue;
            }
            let destination = target.join(entry.file_name());
            fs::copy(entry.path(), &destination).unwrap();
            let modified = entry.metadata().unwrap().modified().unwrap();
            fs::File::open(&destination)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        }
    }

    #[tokio::test]
    async fn a_keep_both_after_a_configuration_change_writes_nothing() {
        let (directory, service) = fixture();
        let (created, token) = conflicted_pair(directory.path(), &service).await;
        let right = directory.path().join("Both-right");
        // The new right root holds the same versions: only the revision
        // check, not the content one, can stop the stale choice.
        let fresh = directory.path().join("Both-fresh");
        clone_root(&right, &fresh);
        let mut moved = input(directory.path(), "Temp");
        moved["name"] = json!("Both");
        moved["left_root"] = json!(directory.path().join("Both-left").as_os_str().as_bytes());
        moved["right_root"] = json!(fresh.as_os_str().as_bytes());
        service
            .handle(Request::call(
                2,
                PAIR_UPDATE,
                Some(json!({"id": created["id"], "revision": 1, "configuration": moved})),
            ))
            .await
            .unwrap();

        let both =
            json!({"id": created["id"], "path": b"text.md", "keep": "both", "review_token": token});
        assert_eq!(
            service
                .handle(Request::call(3, SYNC_RESOLVE, Some(both)))
                .await
                .unwrap_err()
                .code(),
            foldover_proto::local::PREVIEW_REQUIRED
        );
        // Nothing may have been written into the new root.
        let names: Vec<_> = fs::read_dir(&fresh)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["text.md"], "{names:?}");
    }

    #[tokio::test]
    async fn a_resolution_cannot_follow_a_newer_preview() {
        let (directory, service) = fixture();
        let (created, token) = conflicted_pair(directory.path(), &service).await;
        let key = json!({"id": created["id"]});
        // A second client previews a changed plan; its conflicts differ.
        fs::write(directory.path().join("Both-right/more"), b"new").unwrap();
        service
            .handle(Request::call(4, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let previewed = settled(&service, &key).await;
        assert_ne!(previewed["preview"]["review_token"], token);

        let resolve =
            json!({"id": created["id"], "path": b"text.md", "keep": "left", "review_token": token});
        assert_eq!(
            service
                .handle(Request::call(5, SYNC_RESOLVE, Some(resolve)))
                .await
                .unwrap_err()
                .code(),
            foldover_proto::local::PREVIEW_REQUIRED
        );
        // The newer preview's own token resolves its conflict.
        let resolve = json!({"id": created["id"], "path": b"text.md", "keep": "left", "review_token": previewed["preview"]["review_token"]});
        service
            .handle(Request::call(6, SYNC_RESOLVE, Some(resolve)))
            .await
            .unwrap();
    }

    /// A held engine lock — a long pair save or snapshot write — must not
    /// park the runtime: paging a preview waits off it, so other requests
    /// still answer.
    #[tokio::test]
    async fn paging_items_waits_for_the_engine_off_the_runtime() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();

        let engine = Arc::clone(&service.engine);
        let (locked, held) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _engine = engine.lock().unwrap();
            locked.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(2));
        });
        held.recv().unwrap();

        let started = std::time::Instant::now();
        let query = json!({"id": created["id"], "review_token": "ab".repeat(32)});
        let service = Arc::new(service);
        let paging = tokio::spawn({
            let service = Arc::clone(&service);
            async move {
                service
                    .handle(Request::call(2, SYNC_ITEMS, Some(query)))
                    .await
            }
        });
        // Let the paging request run first on this single-threaded runtime.
        tokio::task::yield_now().await;
        service
            .handle(Request::call(3, DAEMON_STATUS, None))
            .await
            .unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(1));

        assert!(paging.await.unwrap().is_err());
        holder.join().unwrap();
    }

    #[tokio::test]
    async fn a_preview_token_covers_items_beyond_the_first_page() {
        let (directory, service) = fixture();
        let pair_input = input(directory.path(), "Many");
        let left = directory.path().join("Many-left");
        for index in 0..150_u32 {
            fs::write(left.join(format!("file{index:03}")), b"x").unwrap();
        }
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(pair_input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        service
            .handle(Request::call(2, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let first = settled_slow(&service, &key).await;
        assert_eq!(first["preview"]["items"].as_array().unwrap().len(), 100);

        // A change beyond the response's 100-item page must change the
        // token: approval cannot bind to a truncated view of the plan.
        fs::write(left.join("file149"), b"edited").unwrap();
        service
            .handle(Request::call(3, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let second = settled_slow(&service, &key).await;
        assert_eq!(first["preview"]["items"], second["preview"]["items"]);
        assert_ne!(
            first["preview"]["review_token"],
            second["preview"]["review_token"]
        );
    }

    #[tokio::test]
    async fn a_run_cannot_approve_deletions_it_never_reviewed() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Docs");
        let left = directory.path().join("Docs-left");
        let right = directory.path().join("Docs-right");
        for index in 1..=60_u32 {
            fs::write(left.join(format!("file{index:03}")), b"data").unwrap();
        }
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input)))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        let run = |right_deletions| json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": right_deletions});
        assert_eq!(first_sync_slow(&service, &key).await["state"], "finished");

        // Deleting 51 of 60 trips the fuse; approving without ever holding
        // the reviewed plan must not authorize it.
        for index in 1..=51_u32 {
            fs::remove_file(left.join(format!("file{index:03}"))).unwrap();
        }
        service
            .handle(Request::call(3, SYNC_RUN, Some(run(51))))
            .await
            .unwrap();
        let stopped = settled_slow(&service, &key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");
        for index in 1..=60_u32 {
            assert_eq!(
                fs::read(right.join(format!("file{index:03}"))).unwrap(),
                b"data"
            );
        }
        assert!(!right.join(".foldover/archive").exists());
    }

    #[tokio::test]
    async fn a_pair_with_a_running_job_cannot_be_removed() {
        let (directory, service) = fixture();
        let pair = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        let id: PairId = pair["id"].as_str().unwrap().parse().unwrap();
        let remove = || {
            Request::call(
                2,
                PAIR_REMOVE,
                Some(json!({"id": pair["id"], "revision": 1})),
            )
        };

        service.jobs.force_status(
            id,
            SyncStatus::Working {
                job: SyncJob::Run,
                cancelling: false,
                progress: SyncProgress::default(),
                pair: pair_context(&service, id),
            },
        );
        assert_eq!(
            service.handle(remove()).await.unwrap_err().code(),
            foldover_proto::local::SYNC_BUSY
        );
        service
            .handle(Request::call(3, PAIR_GET, Some(json!({"id": pair["id"]}))))
            .await
            .unwrap();

        service.jobs.force_status(
            id,
            SyncStatus::Failed {
                message: "read error".into(),
            },
        );
        service.handle(remove()).await.unwrap();
    }

    #[tokio::test]
    async fn a_removal_in_progress_rejects_new_job_claims() {
        let (directory, service) = fixture();
        let pair = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        fs::write(directory.path().join("Docs-left/file"), b"data").unwrap();
        let (reached, release) = service.jobs.gate_mutation();
        let removing = service.clone();
        let id = pair["id"].clone();
        let remover = tokio::spawn(async move {
            removing
                .handle(Request::call(
                    2,
                    PAIR_REMOVE,
                    Some(json!({"id": id, "revision": 1})),
                ))
                .await
        });
        // The removal passed its busy check and waits before the delete.
        tokio::task::spawn_blocking(move || reached.recv().unwrap())
            .await
            .unwrap();
        // A claim landing in that window must not win.
        let attempt = service
            .handle(Request::call(
                3,
                SYNC_PREVIEW,
                Some(json!({"id": pair["id"]})),
            ))
            .await;
        release.send(()).unwrap();
        let removed = remover.await.unwrap();
        assert_eq!(
            attempt.unwrap_err().code(),
            foldover_proto::local::SYNC_BUSY
        );
        removed.unwrap();
        assert_eq!(
            service
                .handle(Request::call(4, PAIR_GET, Some(json!({"id": pair["id"]}))))
                .await
                .unwrap_err()
                .code(),
            PAIR_NOT_FOUND
        );
    }

    #[tokio::test]
    async fn edits_during_a_job_are_saved_for_the_next_run() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Docs");
        let pair = service
            .handle(Request::call(1, PAIR_CREATE, Some(input.clone())))
            .await
            .unwrap();
        let id: PairId = pair["id"].as_str().unwrap().parse().unwrap();
        let mut renamed = input.clone();
        renamed["name"] = json!("Renamed");
        let update = || {
            Request::call(
                2,
                PAIR_UPDATE,
                Some(
                    json!({"id": pair["id"], "revision": pair["revision"], "configuration": renamed.clone()}),
                ),
            )
        };

        service.jobs.force_status(
            id,
            SyncStatus::Working {
                job: SyncJob::Run,
                cancelling: false,
                progress: SyncProgress::default(),
                pair: pair_context(&service, id),
            },
        );
        let saved = service.handle(update()).await.unwrap();
        assert_eq!(saved["revision"], 2);
        assert_eq!(
            service
                .handle(Request::call(3, PAIR_GET, Some(json!({"id": pair["id"]}))))
                .await
                .unwrap()["configuration"]["name"],
            "Renamed"
        );

        // A claimed job still reads and commits under its original
        // revision, even if its worker has not read the inputs yet.
        {
            let engine = service.engine.lock().unwrap();
            let inputs = engine.run_inputs(id).unwrap();
            let run = foldover_engine::PairRun::prepare(
                inputs,
                &mut || foldover_types::ScanControl::Continue,
                &sync::Progress::default(),
            )
            .unwrap();
            assert_eq!(run.revision(), 1);
        }
        assert_eq!(
            service.handle(update()).await.unwrap_err().code(),
            STALE_REVISION
        );

        service.jobs.force_status(
            id,
            SyncStatus::Failed {
                message: "read error".into(),
            },
        );
        let mut next = renamed.clone();
        next["options"]["filters"] = json!(["*.cache"]);
        let updated = service
            .handle(Request::call(
                4,
                PAIR_UPDATE,
                Some(json!({"id": pair["id"], "revision": 2, "configuration": next})),
            ))
            .await
            .unwrap();
        assert_eq!(updated["revision"], 3);
    }

    #[tokio::test]
    async fn an_edit_before_a_claimed_worker_starts_only_changes_the_next_job() {
        let (directory, service) = fixture();
        let configuration = input(directory.path(), "Docs");
        let left = directory.path().join("Docs-left");
        let right = directory.path().join("Docs-right");
        fs::write(left.join("first.cache"), b"original run").unwrap();
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(configuration.clone())))
            .await
            .unwrap();
        let key = json!({"id": created["id"]});
        service
            .handle(Request::call(2, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let preview = settled(&service, &key).await;

        let (reached, release) = service.jobs.gate_job();
        service
            .handle(Request::call(
                3,
                SYNC_RUN,
                Some(json!({
                    "id": created["id"], "approved_left_deletions": 0,
                    "approved_right_deletions": 0,
                    "review_token": preview["preview"]["review_token"],
                })),
            ))
            .await
            .unwrap();
        tokio::task::spawn_blocking(move || {
            reached
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
        })
        .await
        .unwrap();

        let mut edited = configuration;
        edited["options"]["filters"] = json!(["*.cache"]);
        let saved = service
            .handle(Request::call(
                4,
                PAIR_UPDATE,
                Some(json!({
                    "id": created["id"], "revision": 1, "configuration": edited,
                })),
            ))
            .await;
        release.send(()).unwrap();
        assert_eq!(saved.unwrap()["revision"], 2);
        let finished = settled(&service, &key).await;
        assert_eq!(finished["state"], "finished", "{finished}");
        assert_eq!(
            fs::read(right.join("first.cache")).unwrap(),
            b"original run"
        );

        fs::write(left.join("next.cache"), b"excluded next run").unwrap();
        fs::write(left.join("next.txt"), b"included next run").unwrap();
        service
            .handle(Request::call(5, SYNC_PREVIEW, Some(key.clone())))
            .await
            .unwrap();
        let next = settled(&service, &key).await;
        assert_eq!(next["state"], "previewed", "{next}");
        assert_eq!(next["preview"]["pair_revision"], 2);
        let items = next["preview"]["items"].as_array().unwrap();
        assert!(items.iter().any(|item| item["path"] == json!(b"next.txt")));
        assert!(
            !items
                .iter()
                .any(|item| item["path"] == json!(b"next.cache"))
        );
        assert!(!right.join("next.cache").exists());
        assert_eq!(
            fs::read(right.join("first.cache")).unwrap(),
            b"original run"
        );
    }

    #[tokio::test]
    async fn an_update_in_progress_rejects_new_job_claims() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Docs");
        let pair = service
            .handle(Request::call(1, PAIR_CREATE, Some(input.clone())))
            .await
            .unwrap();
        fs::write(directory.path().join("Docs-left/file"), b"data").unwrap();
        let mut renamed = input.clone();
        renamed["name"] = json!("Renamed");
        let (reached, release) = service.jobs.gate_mutation();
        let updating = service.clone();
        let id = pair["id"].clone();
        let updater = tokio::spawn(async move {
            updating
                .handle(Request::call(
                    2,
                    PAIR_UPDATE,
                    Some(json!({"id": id, "revision": 1, "configuration": renamed})),
                ))
                .await
        });
        // The update waits before its engine write.
        tokio::task::spawn_blocking(move || reached.recv().unwrap())
            .await
            .unwrap();
        // A claim landing in that window must not win.
        let attempt = service
            .handle(Request::call(
                3,
                SYNC_PREVIEW,
                Some(json!({"id": pair["id"]})),
            ))
            .await;
        release.send(()).unwrap();
        let updated = updater.await.unwrap();
        assert_eq!(
            attempt.unwrap_err().code(),
            foldover_proto::local::SYNC_BUSY
        );
        updated.unwrap();
        // With the mutation done, the pair takes jobs again.
        assert_eq!(
            service
                .handle(Request::call(
                    4,
                    SYNC_PREVIEW,
                    Some(json!({"id": pair["id"]})),
                ))
                .await
                .unwrap()["state"],
            "working"
        );
    }

    #[tokio::test]
    async fn a_late_folder_probe_never_replaces_a_result_waiting_for_review() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        let id: PairId = created["id"].as_str().unwrap().parse().unwrap();

        // A probe result landing late must not hide a state a person is
        // reviewing, an active job, or a pair mid-configuration.
        for status in [
            SyncStatus::Previewed {
                preview: sync_preview(),
            },
            SyncStatus::NeedsApproval {
                preview: sync_preview(),
            },
            SyncStatus::Failed {
                message: "read error".into(),
            },
            SyncStatus::Working {
                job: SyncJob::Run,
                cancelling: false,
                progress: SyncProgress::default(),
                pair: pair_context(&service, id),
            },
        ] {
            service.jobs.force_status(id, status.clone());
            service.jobs.wait_for(id, Side::Left);
            assert_eq!(service.jobs.status(id), status);
        }

        service.jobs.force_status(id, SyncStatus::Idle);
        {
            let _mutation = service.jobs.mutation(id).unwrap();
            service.jobs.wait_for(id, Side::Right);
            assert_eq!(service.jobs.status(id), SyncStatus::Idle);
        }

        // Finished and unstarted pairs still show the wait.
        service
            .jobs
            .force_status(id, sync_finished(Completion::Finished));
        service.jobs.wait_for(id, Side::Left);
        assert!(matches!(
            service.jobs.status(id),
            SyncStatus::Waiting { .. }
        ));
        service
            .jobs
            .force_status(id, sync_finished(Completion::Cancelled));
        service.jobs.wait_for(id, Side::Right);
        assert!(matches!(
            service.jobs.status(id),
            SyncStatus::Waiting { .. }
        ));
    }

    /// Run two syncs so `file` lands in the pair's right-side archive;
    /// returns the archive run name.
    async fn archived_run(
        directory: &Path,
        service: &Service,
        created: &Value,
        folder: &str,
    ) -> Value {
        let left = directory.join(format!("{folder}-left"));
        let key = json!({"id": created["id"]});
        let run = json!({"id": created["id"], "approved_left_deletions": 0, "approved_right_deletions": 0});
        fs::write(left.join("file"), b"data").unwrap();
        first_sync(service, &key).await;
        fs::remove_file(left.join("file")).unwrap();
        service
            .handle(Request::call(3, SYNC_RUN, Some(run.clone())))
            .await
            .unwrap();
        // The emptied left side archives on the right only after review.
        let stopped = settled(service, &key).await;
        assert_eq!(stopped["state"], "needsApproval", "{stopped}");
        let mut reviewed = run.clone();
        reviewed["review_token"] = stopped["preview"]["review_token"].clone();
        service
            .handle(Request::call(3, SYNC_RUN, Some(reviewed)))
            .await
            .unwrap();
        assert_eq!(settled(service, &key).await["result"]["archived"], 1);
        let runs = service
            .handle(Request::call(
                4,
                ARCHIVE_RUNS,
                Some(json!({
                    "id": created["id"],
                    "revision": created["revision"],
                    "side": "right"
                })),
            ))
            .await
            .unwrap();
        runs["runs"][0]["name"].clone()
    }

    #[tokio::test]
    async fn a_put_back_in_progress_rejects_new_job_claims() {
        let (directory, service) = fixture();
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory.path(), "Docs")),
            ))
            .await
            .unwrap();
        let run_name = archived_run(directory.path(), &service, &created, "Docs").await;
        let put_back = json!({
            "id": created["id"],
            "revision": created["revision"],
            "side": "right",
            "run": run_name,
            "path": b"file"
        });

        let (reached, release) = service.jobs.gate_mutation();
        let restoring = service.clone();
        let put = tokio::spawn(async move {
            restoring
                .handle(Request::call(5, ARCHIVE_PUT_BACK, Some(put_back)))
                .await
        });
        // The put-back passed its idle check and waits before writing.
        tokio::task::spawn_blocking(move || reached.recv().unwrap())
            .await
            .unwrap();
        // Cancellation and claims landing in that window: cancel stays a
        // cheap no-op, but a claim must not win.
        service
            .handle(Request::call(
                6,
                SYNC_CANCEL,
                Some(json!({"id": created["id"]})),
            ))
            .await
            .unwrap();
        let attempt = service
            .handle(Request::call(
                7,
                SYNC_PREVIEW,
                Some(json!({"id": created["id"]})),
            ))
            .await;
        release.send(()).unwrap();
        put.await.unwrap().unwrap();
        assert_eq!(
            attempt.unwrap_err().code(),
            foldover_proto::local::SYNC_BUSY
        );
        // With the put-back done, the pair takes jobs again.
        assert_eq!(
            service
                .handle(Request::call(
                    8,
                    SYNC_PREVIEW,
                    Some(json!({"id": created["id"]}))
                ))
                .await
                .unwrap()["state"],
            "working"
        );
    }

    #[tokio::test]
    async fn a_configuration_change_in_progress_rejects_put_backs() {
        let (directory, service) = fixture();
        let input = input(directory.path(), "Docs");
        let created = service
            .handle(Request::call(1, PAIR_CREATE, Some(input.clone())))
            .await
            .unwrap();
        let run_name = archived_run(directory.path(), &service, &created, "Docs").await;
        let mut renamed = input.clone();
        renamed["name"] = json!("Renamed");

        let (reached, release) = service.jobs.gate_mutation();
        let updating = service.clone();
        let (id, revision) = (created["id"].clone(), created["revision"].clone());
        let update = tokio::spawn(async move {
            updating
                .handle(Request::call(
                    5,
                    PAIR_UPDATE,
                    Some(json!({"id": id, "revision": revision, "configuration": renamed})),
                ))
                .await
        });
        // The update holds the pair and parks before its engine write.
        tokio::task::spawn_blocking(move || reached.recv().unwrap())
            .await
            .unwrap();
        // A put-back must not write while the configuration changes.
        let put_back = service
            .handle(Request::call(
                6,
                ARCHIVE_PUT_BACK,
                Some(json!({
                    "id": created["id"],
                    "revision": created["revision"],
                    "side": "right",
                    "run": run_name,
                    "path": b"file"
                })),
            ))
            .await;
        release.send(()).unwrap();
        let updated = update.await.unwrap().unwrap();
        assert_eq!(
            put_back.unwrap_err().code(),
            foldover_proto::local::SYNC_BUSY
        );

        // The archive window listed the old configuration. Once that edit
        // lands, recovery must not silently follow the pair to its new roots.
        let stale = service
            .handle(Request::call(
                7,
                ARCHIVE_PUT_BACK,
                Some(json!({
                    "id": created["id"],
                    "revision": created["revision"],
                    "side": "right",
                    "run": run_name,
                    "path": b"file"
                })),
            ))
            .await
            .unwrap_err();
        assert_eq!(stale.code(), foldover_proto::local::STALE_REVISION);
        assert!(!directory.path().join("Docs-right/file").exists());

        // Refreshing the pair revision makes the same deliberate recovery
        // valid again.
        service
            .handle(Request::call(
                8,
                ARCHIVE_PUT_BACK,
                Some(json!({
                    "id": updated["id"],
                    "revision": updated["revision"],
                    "side": "right",
                    "run": run_name,
                    "path": b"file"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(
            fs::read(directory.path().join("Docs-right/file")).unwrap(),
            b"data"
        );
    }

    /// Create a pair, sync `text.md`, edit it on both sides and preview,
    /// leaving a both-changed conflict in the pair's latest preview.
    /// Returns the created pair and the preview's review token.
    async fn conflicted_pair(directory: &Path, service: &Service) -> (Value, Value) {
        let created = service
            .handle(Request::call(
                1,
                PAIR_CREATE,
                Some(input(directory, "Both")),
            ))
            .await
            .unwrap();
        let (left, right) = (directory.join("Both-left"), directory.join("Both-right"));
        let key = json!({"id": created["id"]});
        fs::write(left.join("text.md"), b"base").unwrap();
        first_sync(service, &key).await;
        fs::write(left.join("text.md"), b"left").unwrap();
        fs::write(right.join("text.md"), b"right").unwrap();
        service
            .handle(Request::call(3, SYNC_PREVIEW, Some(key)))
            .await
            .unwrap();
        let previewed = settled(service, &json!({"id": created["id"]})).await;
        let token = previewed["preview"]["review_token"].clone();
        (created, token)
    }

    // A resolution that passed its conflict check and parks before writing
    // must still own the pair: a claim landing in that window is refused.
    async fn claim_during_resolution(
        service: &Service,
        created: &Value,
        keep: &str,
        token: &Value,
    ) -> Value {
        let (reached, release) = service.jobs.gate_mutation();
        let resolving = service.clone();
        let request = Request::call(
            4,
            SYNC_RESOLVE,
            Some(
                json!({"id": created["id"], "path": b"text.md", "keep": keep, "review_token": token}),
            ),
        );
        let resolver = tokio::spawn(async move { resolving.handle(request).await });
        tokio::task::spawn_blocking(move || reached.recv().unwrap())
            .await
            .unwrap();
        let attempt = service
            .handle(Request::call(
                5,
                SYNC_PREVIEW,
                Some(json!({"id": created["id"]})),
            ))
            .await;
        release.send(()).unwrap();
        let resolved = resolver.await.unwrap();
        assert_eq!(
            attempt.unwrap_err().code(),
            foldover_proto::local::SYNC_BUSY,
            "keep={keep}"
        );
        resolved.unwrap()
    }

    #[tokio::test]
    async fn a_keep_both_in_progress_rejects_new_job_claims() {
        let (directory, service) = fixture();
        let (created, token) = conflicted_pair(directory.path(), &service).await;
        let status = claim_during_resolution(&service, &created, "both", &token).await;
        assert_eq!(status["state"], "previewed");
    }

    #[tokio::test]
    async fn a_resolve_in_progress_rejects_new_job_claims() {
        let (directory, service) = fixture();
        let (created, token) = conflicted_pair(directory.path(), &service).await;
        let status = claim_during_resolution(&service, &created, "left", &token).await;
        assert_eq!(status["state"], "previewed");
    }
}
