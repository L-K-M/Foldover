//! `foldover-types` — vocabulary. Domain values, enums and errors shared
//! by every crate; data only, so it can't become a catch-all. May be
//! used anywhere and depends on no other Foldover crate. See PLAN.md §4.4.

mod device;
mod endpoint_id;
mod metadata_policy;
mod names;
mod options;
mod pair;
mod path_map;
mod prefix_index;
mod reconcile;
mod review;
mod root;
mod share;
mod sync_path;

pub use pair::{
    FolderRole, InvalidPair, LocalRoot, MAX_LOCAL_ROOT_BYTES, MAX_PAIR_NAME_BYTES, PairConfig,
    PairDraft, PairId,
};
pub use prefix_index::PathPrefixIndex;

pub use device::{DeviceId, InvalidDeviceId, MAX_DEVICE_NAME_BYTES, UNNAMED_COMPUTER, device_name};
pub use endpoint_id::EndpointId;
pub use metadata_policy::{MetadataPolicy, Propagation};
pub use names::{CaseMatching, NameMatching, UnicodeMatching};
pub use options::{
    DailySchedule, Durability, Filters, FolderRecords, LocalDateTime, MIN_BANDWIDTH_LIMIT,
    PairOptions, RemoteStats, RemovalProtection, ReviewPolicy, Schedule, ScheduleInterval,
    TimeOfDay, Weekday, Weekdays,
};
pub use path_map::{InvalidSortedPathMap, PathMap, PathMapBuilder, PathMapIter};
pub use review::{InvalidReviewToken, ReviewToken};
pub use root::{PairRoot, PeerRoot, SftpRoot};
pub use share::{InvalidShareId, ShareId};

pub use reconcile::{
    BaselineEntry, BaselineMismatch, ChangeKind, ConflictKind, Digest, EntryContent, EntryDecision,
    EntryKind, EntryVersion, Resolution, Side, Skip, SyncMode,
};
pub use sync_path::{InvalidSyncPath, SyncPath};

/// Cooperative cancellation between bounded scan/read steps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScanControl {
    Continue,
    Cancel,
}

/// How hard a run may work the Mac (ADR 0054).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effort {
    /// Every worker its folders allow, at normal priority: what a person
    /// waits for.
    Full,
    /// Low priority, and one reader or copy at a time where the processor,
    /// not the network, limits the work: automatic syncs, by default.
    Gentle,
}
