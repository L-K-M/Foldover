//! `foldover-os` — driver layer. Host facilities: power assertions,
//! network path (expensive/constrained), Keychain and Secret Service,
//! cloud-managed folder detection, thread priority and local wall-clock
//! time. Calls the
//! OS directly; depends only on the vocabulary crate. See PLAN.md §4.4.

mod cloud;

#[allow(unsafe_code)]
mod clock;

mod peer_identity;

pub use cloud::{CloudProvider, cloud_provider, current_cloud_provider};
pub use peer_identity::{IdentityStoreError, PeerIdentityStore};

#[cfg(target_os = "macos")]
pub use peer_identity::KeychainIdentityStore;
#[cfg(all(target_os = "linux", feature = "linux-keyring"))]
pub use peer_identity::SecretServiceIdentityStore;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mount;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod power;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod environment;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod qos;

use std::io;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::time::SystemTime;

use foldover_types::{Effort, LocalDateTime};

/// `at` in the machine's local time zone, for calendar schedules
/// (PLAN.md §3.5); `None` when the C library cannot answer.
pub fn local_time(at: SystemTime) -> Option<LocalDateTime> {
    clock::local_time(at)
}

/// systemd's program, and the installed unit of the user's agent.
#[cfg(target_os = "linux")]
const SYSTEMCTL: &str = "/usr/bin/systemctl";
#[cfg(target_os = "linux")]
const USER_AGENT: &str = "foldoverd.service";

/// Start the installed service for this login only. Never enable it at
/// login or run a second, unsupervised agent when systemd is unavailable.
pub fn start_user_agent() -> io::Result<()> {
    user_agent_service("start", "start")
}

/// Restart the installed service for this login, as after an update
/// replaced its program while it kept running. A service systemd is not
/// running stays as it is.
pub fn restart_user_agent() -> io::Result<()> {
    user_agent_service("try-restart", "restart")
}

/// Ask systemd's user manager for `request`, systemctl's own word for
/// what `action` names for the person. Where no user service runs the
/// agent, nothing can.
fn user_agent_service(request: &str, action: &str) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // The complaints are told apart by their English words, whatever
        // language the login uses.
        let result = std::process::Command::new(SYSTEMCTL)
            .env("LC_ALL", "C")
            .args(["--user", "--no-ask-password", request, USER_AGENT])
            .output()
            .map_err(|error| service_missing(action, error))?;
        if result.status.success() {
            return Ok(());
        }
        Err(io::Error::other(service_failure(
            action,
            &String::from_utf8_lossy(&result.stderr),
        )))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (request, action);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "No user service runs the agent on this system",
        ))
    }
}

/// What it means when systemctl cannot run at all: a system without
/// systemd has no program to ask. Any other failure is passed on.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn service_missing(action: &str, error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::NotFound {
        return io::Error::other(format!(
            "systemd is not installed, so Foldover could not {action} its background agent. \
             Start foldoverd from a terminal, then try again."
        ));
    }
    error
}

/// What systemd's complaint means for the person.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn service_failure(action: &str, reported: &str) -> String {
    let reported = reported.trim();
    // A login without a user manager, as over plain SSH or after `su`,
    // has no bus to reach systemd on.
    if reported.contains("Failed to connect to bus") {
        return format!(
            "systemd is not available for this login, so Foldover could not {action} its \
             background agent. Start foldoverd from a terminal, then try again."
        );
    }
    if reported.contains("not found") {
        return format!(
            "The Foldover background service is not installed, so Foldover could not {action} \
             its background agent. Reinstall Foldover, or start foldoverd from a terminal."
        );
    }
    if reported.is_empty() {
        return format!("systemd did not say why it could not {action} the background agent.");
    }
    format!("systemd could not {action} the background agent. {reported}")
}

/// This computer's name for other Macs, e.g. "Studio-iMac" from
/// `Studio-iMac.local`; "Mac" when the system reports none.
pub fn computer_name() -> String {
    let name = rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned();
    let name = name
        .strip_suffix(".local")
        .unwrap_or(&name)
        .trim()
        .to_owned();
    if name.is_empty() {
        return String::from("Mac");
    }
    name
}

/// Keeps the Mac from sleeping when idle until dropped. Sleep the person
/// chooses, such as closing the lid, still happens.
pub struct IdleSleepAssertion {
    /// Held for its release on drop.
    #[cfg(target_os = "macos")]
    _held: power::Assertion,
}

impl IdleSleepAssertion {
    /// `reason` names the assertion in `pmset -g assertions`, e.g.
    /// "Foldover is syncing Photos". `None` on systems without power
    /// assertions, so a failure where they exist is always an error.
    pub fn take(reason: &str) -> io::Result<Option<Self>> {
        #[cfg(target_os = "macos")]
        return power::Assertion::prevent_idle_sleep(reason).map(|held| Some(Self { _held: held }));
        #[cfg(not(target_os = "macos"))]
        {
            let _ = reason;
            Ok(None)
        }
    }
}

/// Holds the calling thread at the priority a run's effort asks for, and
/// restores the thread's previous priority when dropped (ADR 0054).
/// macOS threads never inherit their creator's priority, so every thread
/// a gentle run starts enters its effort itself.
#[must_use = "the priority lasts only while the guard lives"]
pub struct ThreadEffort {
    #[cfg(target_os = "macos")]
    _lowered: Option<qos::Lowered>,
    /// Restoring changes the calling thread, so the guard stays on it.
    _thread: PhantomData<*const ()>,
}

impl ThreadEffort {
    /// `Full` leaves the thread as it is. `Gentle` moves a thread above
    /// the utility class down to it, so the system runs it after the
    /// person's own work and prefers efficiency cores. A thread the system
    /// refuses to lower keeps its priority: priority is advice, and
    /// stopping a sync over it would be worse. Elsewhere this does nothing.
    pub fn enter(effort: Effort) -> Self {
        #[cfg(target_os = "macos")]
        return Self {
            _lowered: match effort {
                Effort::Full => None,
                Effort::Gentle => qos::lower_to_utility(),
            },
            _thread: PhantomData,
        };
        #[cfg(not(target_os = "macos"))]
        {
            let _ = effort;
            Self {
                _thread: PhantomData,
            }
        }
    }
}

/// Whether the system asks apps to save power.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PowerMode {
    Normal,
    LowPower,
}

/// Low Power Mode on macOS; always `Normal` elsewhere.
pub fn power_mode() -> PowerMode {
    #[cfg(target_os = "macos")]
    if environment::low_power_mode() {
        return PowerMode::LowPower;
    }
    PowerMode::Normal
}

/// What using the network costs right now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkCost {
    Unrestricted,
    /// Cellular, or a phone's hotspot.
    Expensive,
    /// Low Data Mode.
    Constrained,
}

/// The current network path's cost on macOS, `None` until the system
/// first reports it, shortly after the first call; `Unrestricted`
/// elsewhere.
pub fn network_cost() -> Option<NetworkCost> {
    #[cfg(target_os = "macos")]
    return environment::network_cost();
    #[cfg(not(target_os = "macos"))]
    Some(NetworkCost::Unrestricted)
}

/// Mount the network share at `url`, e.g. `smb://alice@nas.local/Photos`,
/// under `/Volumes` the way Finder does, with credentials saved in the
/// user's Keychain and never a dialog. Returns the mount points.
pub fn mount_share(url: &str) -> io::Result<Vec<PathBuf>> {
    #[cfg(target_os = "macos")]
    return mount::mount_share(url);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Mounting shares is not supported on this system",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each complaint says what happened and what to do next.
    #[test]
    fn systemd_complaints_say_what_to_do() {
        let no_manager = service_failure("start", "Failed to connect to bus: No medium found\n");
        assert!(
            no_manager.contains("not available for this login"),
            "{no_manager}"
        );
        assert!(no_manager.contains("could not start"), "{no_manager}");
        assert!(no_manager.contains("from a terminal"), "{no_manager}");

        let uninstalled = service_failure(
            "restart",
            "Failed to restart foldoverd.service: Unit foldoverd.service not found.\n",
        );
        assert!(uninstalled.contains("not installed"), "{uninstalled}");
        assert!(uninstalled.contains("could not restart"), "{uninstalled}");

        let silent = service_failure("start", "  \n");
        assert!(silent.contains("did not say why"), "{silent}");

        let masked = service_failure(
            "restart",
            "Failed to restart foldoverd.service: Unit foldoverd.service is masked.\n",
        );
        assert!(
            masked.contains("could not restart the background agent. Failed to restart"),
            "{masked}"
        );
        assert!(masked.ends_with("is masked."), "{masked}");
    }

    /// Where systemd is not installed there is no systemctl to run.
    #[test]
    fn a_missing_systemctl_says_so() {
        let missing = service_missing("restart", io::Error::from(io::ErrorKind::NotFound));
        let message = missing.to_string();
        assert!(message.contains("systemd is not installed"), "{message}");
        assert!(message.contains("could not restart"), "{message}");
        assert!(message.contains("from a terminal"), "{message}");
        let other = service_missing("start", io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(other.kind(), io::ErrorKind::PermissionDenied);
    }
}
