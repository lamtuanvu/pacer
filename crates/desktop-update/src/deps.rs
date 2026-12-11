//! What the update state machine needs from the rest of the service, as traits so that the
//! state machine is tested with fakes and the service wires the real ones (`DesktopUpdateDeps`
//! and `NativeAuthorityProvider` in `src/update/desktop/service.ts`).
use crate::record::{Blocker, BlockerKind, UpdateRecord};
use pacer_desktop_native::ProcessIdentity;
use pacer_desktop_native::adapter::{AdapterFrame, Candidate, Installation, Outcome};
use pacer_desktop_native::pipe::{Handoff, Prepared};
use pacer_foundation::api::{Code, CoreError};
use serde_json::Value;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// A desktop session the native channel verified: signed peer, installation inspected, desktop
/// ready. Never built from a public request (`VerifiedNativeSession`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub installation: Installation,
    pub desktop_client_id: String,
    pub session_id: String,
    pub boot_id: String,
    pub desktop: ProcessIdentity,
    pub service: ProcessIdentity,
}

/// The native channel's authority over desktops (`NativeAuthorityProvider`).
pub trait Native: Send + Sync {
    /// Live, ready desktop sessions.
    fn sessions(&self) -> Vec<Session>;
    /// Rechecks the signed peer, its bundle and installation, and the service itself.
    fn reverify(&self, session: &Session) -> Result<(), CoreError>;
    fn adoptions(&self) -> bool {
        false
    }
    fn inspect_adoption(
        &self,
        _session: &Session,
    ) -> Result<crate::adopt::store::Authority, CoreError> {
        Err(crate::adopt::unavailable())
    }
    fn authorize_adoption(
        &self,
        _session: &Session,
        _record: &crate::adopt::store::Record,
        _prepared: &Prepared,
    ) -> Result<bool, CoreError> {
        Err(crate::adopt::unavailable())
    }
    fn verify_adoption_outcome(
        &self,
        _record: &crate::adopt::store::Record,
        _outcome: Outcome,
    ) -> Result<(Installation, bool), CoreError> {
        Err(crate::adopt::unavailable())
    }
    /// Whether this authority can authorise installs and prove their outcome.
    fn installs(&self) -> bool {
        false
    }
    /// Confirms the durable journal and reservation and records the service grant before the
    /// helper may continue (`authorizeInstall`).
    fn authorize_install(
        &self,
        _session: &Session,
        _prepared: &Prepared,
    ) -> Result<bool, CoreError> {
        Err(unavailable())
    }
    /// A positive, authenticated proof of the outcome; the helper's word alone is not enough
    /// (`verifyOutcome`). Returns the confirmed installation and whether an install was
    /// attempted.
    fn verify_outcome(
        &self,
        _session: &Session,
        _record: &UpdateRecord,
        _outcome: Outcome,
    ) -> Result<(Installation, bool), CoreError> {
        Err(unavailable())
    }
}

/// No desktop channel: every operation is unavailable.
pub struct NoNative;
impl Native for NoNative {
    fn sessions(&self) -> Vec<Session> {
        Vec::new()
    }
    fn reverify(&self, _: &Session) -> Result<(), CoreError> {
        Err(unavailable())
    }
}

/// One helper command (`AdapterRequest`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdapterRequest {
    Check {
        installation_id: String,
        revision: u64,
        nightly: bool,
    },
    Download {
        installation_id: String,
        revision: u64,
        candidate: Candidate,
    },
    Install {
        installation_id: String,
        revision: u64,
        transaction_id: String,
        candidate: Candidate,
        target: Installation,
    },
    Adopt {
        installation_id: String,
        revision: u64,
        transaction_id: String,
        target: Installation,
    },
    RecoverAdoption {
        installation_id: String,
        revision: u64,
        transaction_id: String,
    },
    Recover {
        installation_id: String,
        revision: u64,
        transaction_id: String,
    },
}

impl AdapterRequest {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Adopt { .. } => "adopt",
            Self::RecoverAdoption { .. } => "recover-adoption",
            Self::Check { .. } => "check",
            Self::Download { .. } => "download",
            Self::Install { .. } => "install",
            Self::Recover { .. } => "recover",
        }
    }
    pub fn installation_id(&self) -> &str {
        match self {
            Self::Adopt {
                installation_id, ..
            }
            | Self::RecoverAdoption {
                installation_id, ..
            }
            | Self::Check {
                installation_id, ..
            }
            | Self::Download {
                installation_id, ..
            }
            | Self::Install {
                installation_id, ..
            }
            | Self::Recover {
                installation_id, ..
            } => installation_id,
        }
    }
}

/// Why a helper command failed (`AdapterFailure`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Unavailable,
    Protocol,
    Closed,
    Cancelled,
    Timeout,
    Remote,
    HelperDenied,
    ChannelRetired,
    Integrity,
    Storage,
}

impl Reason {
    /// The adapter's internal diagnostic text (`messages` in `adapter.ts`).
    pub fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "Verified desktop update adapter is unavailable",
            Self::Protocol => "Desktop update adapter protocol was rejected",
            Self::Closed => "Desktop update adapter closed before successful completion",
            Self::Cancelled => "Desktop update adapter operation was cancelled",
            Self::Timeout => "Desktop update adapter operation timed out",
            Self::Remote => "Desktop update adapter could not complete the operation",
            Self::HelperDenied => "Desktop update helper launch was refused by the parent channel",
            Self::ChannelRetired => {
                "Native parent helper channel is retired; restart the service to recover"
            }
            Self::Integrity => "Desktop update helper failed integrity verification",
            Self::Storage => {
                "Desktop update helper could not be staged because of a local storage failure"
            }
        }
    }
}

/// A failed helper command. `handoff` is the safety classification: anything but `None` means
/// the helper may have started changing the app and the reservation must stay held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub reason: Reason,
    pub handoff: Handoff,
    /// The helper ended before any frame (a helper that predates a request key).
    pub before_frames: bool,
    /// An integrity refusal caused by the pacer data folder, not by the signed helper.
    pub data_folder: bool,
}

impl Failure {
    pub fn new(reason: Reason) -> Self {
        Self {
            reason,
            handoff: Handoff::None,
            before_frames: true,
            data_folder: false,
        }
    }
}

/// Callbacks for one running command. All run on the command's thread.
pub struct Hooks<'a> {
    /// Set to stop the command; the adapter answers `Cancelled`.
    pub cancel: &'a AtomicBool,
    pub on_progress: &'a mut dyn FnMut(u64, Option<u64>),
    /// Rechecks the live session, the reservation and the journal; `Ok(false)` revokes, an
    /// error closes the command.
    pub authorize: &'a mut dyn FnMut(&Prepared) -> Result<bool, CoreError>,
    pub on_authorized: &'a mut dyn FnMut(),
}

/// Runs helper commands (`VerifiedPipeFactory` plus `runAdapterCommand`). Blocking.
pub trait Adapter: Send + Sync {
    fn capable(&self, command: &str) -> bool;
    /// Runs `request` to its terminal frame (`checked`, `downloaded` or `outcome`).
    fn run(&self, request: &AdapterRequest, hooks: Hooks<'_>) -> Result<AdapterFrame, Failure>;
}

/// The admission reservation (`reserveIdle`, `releaseReservation`).
pub trait Gate: Send + Sync {
    fn reserve(&self, transaction_id: &str) -> Result<(bool, Vec<Blocker>), CoreError>;
    fn release(&self, transaction_id: &str) -> Result<(), CoreError>;
}

/// The real admission database under `PACER_HOME`.
pub struct Admission(pub std::path::PathBuf);

fn admission_error(error: &pacer_admission::AdmissionError) -> CoreError {
    match error {
        pacer_admission::AdmissionError::Busy | pacer_admission::AdmissionError::Conflict => {
            CoreError::new(Code::Conflict, error.to_string())
        }
        _ => CoreError::new(Code::NotAllowed, error.to_string()),
    }
}

/// `externalBlockers` (`blockers.ts`): every Orca worker in `orca.json` blocks the swap, and
/// unreadable Orca state blocks as needing recovery. TypeScript lets a worker through once Orca
/// proves its terminal closed; the native service cannot query Orca yet, so it never has that
/// proof and keeps every listed worker as a blocker (stricter, RUST-7).
pub fn orca_blockers(pacer_home: &std::path::Path) -> Vec<pacer_admission::Blocker> {
    use pacer_admission::{Blocker, BlockerKind};
    let path = pacer_home.join("orca.json");
    let recovery = || {
        vec![Blocker {
            kind: BlockerKind::Session,
            id: "orca".into(),
            label: "Orca state needs recovery".into(),
        }]
    };
    let text = match std::fs::read(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => return recovery(),
    };
    let Ok(state) = serde_json::from_slice::<Value>(&text) else {
        return recovery();
    };
    let Some(workers) = state["workers"].as_object() else {
        return recovery();
    };
    let mut blockers = Vec::new();
    for (id, worker) in workers {
        let task = worker["taskId"].as_str().filter(|t| !t.is_empty());
        let valid = worker["dispatchId"].as_str().is_some_and(|d| !d.is_empty())
            && task.is_some()
            && worker["executor"].as_str().is_some_and(|e| !e.is_empty())
            && worker["startedAt"].as_f64().is_some_and(f64::is_finite);
        if !valid {
            return recovery();
        }
        blockers.push(Blocker {
            kind: BlockerKind::Session,
            id: task.unwrap_or(id).to_owned(),
            label: "Orca session".into(),
        });
    }
    blockers
}

impl Gate for Admission {
    fn reserve(&self, transaction_id: &str) -> Result<(bool, Vec<Blocker>), CoreError> {
        let external = orca_blockers(&self.0);
        let reservation = pacer_admission::reserve(&self.0, transaction_id, &external)
            .map_err(|e| admission_error(&e))?;
        let blockers = reservation
            .blockers
            .into_iter()
            .map(|b| Blocker {
                kind: match b.kind {
                    pacer_admission::BlockerKind::Task => BlockerKind::Task,
                    pacer_admission::BlockerKind::Session => BlockerKind::Session,
                    pacer_admission::BlockerKind::Launch => BlockerKind::Launch,
                    pacer_admission::BlockerKind::Operation => BlockerKind::Operation,
                },
                id: b.id,
                label: b.label,
            })
            .collect();
        Ok((reservation.reserved, blockers))
    }
    fn release(&self, transaction_id: &str) -> Result<(), CoreError> {
        pacer_admission::release(&self.0, transaction_id).map_err(|e| admission_error(&e))
    }
}

/// Publishes a public status as the `desktop.update` entity.
pub trait Publisher: Send + Sync {
    /// Whether the status reached the outbox.
    fn publish(&self, installation_id: &str, status: &Value) -> bool;
}

/// The link outbox (S1.13 pump delivers it).
pub struct Outbox(pub pacer_foundation::Ctx);
impl Publisher for Outbox {
    fn publish(&self, installation_id: &str, status: &Value) -> bool {
        let event = serde_json::json!({"type":"entity","data":{"kind":"desktop.update","id":installation_id,"value":status}});
        pacer_store::publish::publish(&self.0, &[event])
            .errors
            .is_empty()
    }
}

/// Time and boot identity (`clock`).
pub trait Clock: Send + Sync {
    fn now_s(&self) -> f64;
    fn monotonic_ms(&self) -> f64;
    fn boot_id(&self) -> String;
}

pub struct SystemClock {
    start: std::time::Instant,
    boot: String,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            start: std::time::Instant::now(),
            boot: ProcessIdentity::own()
                .map(|p| p.boot_id)
                .unwrap_or_default(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now_s(&self) -> f64 {
        pacer_foundation::ctx::unix_now()
    }
    fn monotonic_ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }
    fn boot_id(&self) -> String {
        self.boot.clone()
    }
}

/// The update settings in the active strategy, read on every use.
pub trait Settings: Send + Sync {
    fn checks_enabled(&self) -> bool;
    fn nightly(&self) -> bool;
}

pub struct HomeSettings(pub pacer_foundation::Ctx);
impl Settings for HomeSettings {
    fn checks_enabled(&self) -> bool {
        pacer_update::checks_enabled(&self.0)
    }
    fn nightly(&self) -> bool {
        pacer_update::update_channel_is_nightly(&self.0)
    }
}

/// Marks setup health as required after a committed update (`markSetupHealthRequired`):
/// `setup-health.required`, mode 0600, written to a temp file and renamed. Best effort.
pub fn mark_setup_health_required(home: &Path) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let target = home.join("setup-health.required");
    let temp = home.join(format!(
        ".setup-health.required.{}.tmp",
        uuid::Uuid::new_v4()
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&temp)
        .and_then(|mut f| {
            f.write_all(b"1\n")?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, &target));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

pub fn unavailable() -> CoreError {
    CoreError::new(
        Code::NotAllowed,
        "Verified desktop update connection is unavailable",
    )
    .hint("Open a supported desktop connected to this service. Native update registration is required.")
}

/// A random value in `[0, 1)` for the check jitter (`Math.random`).
pub fn random_unit() -> f64 {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let mut word = [0_u8; 8];
    word.copy_from_slice(&bytes[..8]);
    (u64::from_le_bytes(word) >> 11) as f64 / (1_u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::orca_blockers;

    #[test]
    fn orca_workers_block_and_unreadable_orca_state_needs_recovery() {
        let home = tempfile::tempdir().unwrap();
        assert!(orca_blockers(home.path()).is_empty());
        let worker = serde_json::json!({"dispatchId":"d-1","taskId":"t-1","executor":"codex","worktree":null,"terminal":"term-1","startedAt":1.5});
        let state = serde_json::json!({"coordinator":null,"run":null,"workers":{"w-1":worker}});
        std::fs::write(home.path().join("orca.json"), state.to_string()).unwrap();
        let blockers = orca_blockers(home.path());
        assert_eq!(blockers.len(), 1);
        assert_eq!(
            (blockers[0].id.as_str(), blockers[0].label.as_str()),
            ("t-1", "Orca session")
        );
        std::fs::write(home.path().join("orca.json"), "{not json").unwrap();
        assert_eq!(
            orca_blockers(home.path())[0].label,
            "Orca state needs recovery"
        );
        std::fs::write(
            home.path().join("orca.json"),
            r#"{"workers":{"w":{"taskId":""}}}"#,
        )
        .unwrap();
        assert_eq!(orca_blockers(home.path())[0].id, "orca");
    }
}
