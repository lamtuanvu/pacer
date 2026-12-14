//! The service side of the private channel to the desktop update helper (S4.12).
//!
//! The desktop app and its helper are fixed (`desktop/src-tauri/src/ota`), so every byte here
//! follows the helper's own source:
//!
//! - [`frame`]: length-prefixed JSON frames (`u32` big-endian length, 1 to 262,144 bytes), the
//!   framing of both the helper pipe (`ota/wire.rs`) and the control socket (`ota/control.rs`).
//! - [`adapter`]: the helper pipe messages: the `helper-bootstrap` frame, the adapter commands
//!   the service sends, the frames the helper answers with and the install authorisation.
//! - [`pipe`]: the service-side driver of one adapter command over a helper's stdin/stdout,
//!   with the same order, binding, sequence and hand-off rules as `src/update/desktop/adapter.ts`.
//! - [`spawn`]: staging a verified helper copy under `PACER_HOME` and spawning it as a direct
//!   child, so its `getppid()` is the service named in the bootstrap.
//! - [`control`] and [`channel`]: the native control socket: challenge, hello, registered, the
//!   request envelope, per-request peer re-verification and the hello refusal log.
//! - [`peer`]: peer credentials (uid, pid, audit token) and the verifier seam that pins the code
//!   requirement of each role.
//! - [`journal`]: read-only, bounded access to the private records the helper writes under
//!   `desktop-updates/native/`.
//!
//! What a request means for the update record (helper context, readiness, effects) belongs to
//! the update state machine (S4.11) through [`channel::Authority`].
pub mod adapter;
pub mod channel;
pub mod control;
pub mod frame;
pub mod journal;
pub mod peer;
pub mod pipe;
pub mod spawn;
pub mod validate;

/// Code-signing identifiers of one build flavour (`ota/trust_config.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identifiers {
    pub app: &'static str,
    pub cli: &'static str,
    pub helper: &'static str,
}

pub const RELEASE_IDENTIFIERS: Identifiers = Identifiers {
    app: "dev.pacer.desktop",
    cli: "dev.pacer.cli",
    helper: "dev.pacer.desktop.update-helper",
};

pub const FIXTURE_IDENTIFIERS: Identifiers = Identifiers {
    app: "dev.pacer.desktop.fixture",
    cli: "dev.pacer.desktop.fixture.cli",
    helper: "dev.pacer.desktop.fixture.update-helper",
};

/// The identifiers this build trusts. Only the `ota-fixture` cargo feature selects the fixture
/// set; no runtime environment can.
#[cfg(feature = "ota-fixture")]
pub const IDENTIFIERS: Identifiers = FIXTURE_IDENTIFIERS;
#[cfg(not(feature = "ota-fixture"))]
pub const IDENTIFIERS: Identifiers = RELEASE_IDENTIFIERS;

/// A process incarnation: pid, boot session and start time (`ProcessIdentity` in the helper).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub boot_id: String,
    pub birth: String,
}

impl ProcessIdentity {
    /// The live identity of `pid`, or `None` when it cannot be read.
    pub fn of(pid: u32) -> Option<Self> {
        let (pid, boot_id, birth) = pacer_admission::process_identity(pid)?;
        Some(Self {
            pid: u32::try_from(pid).ok()?,
            boot_id,
            birth,
        })
    }

    pub fn own() -> Option<Self> {
        Self::of(std::process::id())
    }

    /// True while `self.pid` still names this incarnation.
    pub fn alive(&self) -> bool {
        Self::of(self.pid).as_ref() == Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "ota-fixture"))]
    #[test]
    fn a_build_without_the_fixture_feature_trusts_only_release_identifiers() {
        assert_eq!(IDENTIFIERS, RELEASE_IDENTIFIERS);
        assert_ne!(IDENTIFIERS.app, FIXTURE_IDENTIFIERS.app);
    }

    #[test]
    fn own_identity_is_readable_and_stable() {
        let own = ProcessIdentity::own();
        assert!(own.is_some());
        assert_eq!(own, ProcessIdentity::own());
        assert!(own.is_some_and(|own| own.alive()));
    }
}
