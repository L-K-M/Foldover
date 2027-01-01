//! Paired Macs (ADR 0031). The peer link runs outside the engine lock; the
//! engine records the devices both people confirmed.

use std::time::Duration;

pub use foldover_endpoint::{
    Answer, Decision, FileServer, FolderCache, LinkError, NearbyMac, NotRecorded, PeerHost,
    PeerIdentity, PeerLink, PendingPairing, Presence, serve_folder,
};

/// Use the desktop credential store so a restart keeps existing pairings.
/// Standalone headless builds retain their session-only identity.
pub fn peer_identity() -> Result<PeerIdentity, LinkError> {
    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-keyring")
    ))]
    return foldover_endpoint::load_peer_identity()
        .map_err(|error| LinkError::Identity(error.to_string()));
    #[cfg(not(any(
        target_os = "macos",
        all(target_os = "linux", feature = "linux-keyring")
    )))]
    Ok(PeerIdentity::generate()?)
}

/// This computer's name for other Macs.
pub fn computer_name() -> String {
    foldover_host::computer_name()
}

/// How long browsing for file servers may take; the pair editor waits on it.
const SERVER_BROWSE: Duration = Duration::from_secs(2);

/// SMB file servers on the local network (PLAN.md §3.8), for the pair
/// editor's nearby list. Blocks for about two seconds; call it off the
/// runtime.
pub fn nearby_file_servers() -> Result<Vec<FileServer>, LinkError> {
    foldover_endpoint::file_servers(SERVER_BROWSE)
        .map_err(|error| LinkError::Discovery(error.to_string()))
}
