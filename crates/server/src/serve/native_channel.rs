//! The native helper channel when the TypeScript core is off (S4.12): the Rust service answers
//! the desktop helper's control socket itself, with `pacer-desktop-native`.
//!
//! Release builds pin each role's code requirement to the compiled Developer ID Team through
//! [`TrustCode`]. Until the update state machine (S4.11) supplies the authority, a release build
//! does not open the core-off socket at all, so the desktop sees no service channel, as before.
//! The acceptance harness opens it under `PACER_TEST_SEAM_NATIVE_ROOT` (test-seams builds only),
//! with executable pins standing in for code signatures and the refusing default authority.
use super::native_trust::{NativeRole, NativeTrust};
use pacer_desktop_native::peer::{CodeIdentity, ProcessDetails, Role};
use std::path::Path;

/// Code requirements from the compiled signing pins.
pub struct TrustCode(pub NativeTrust);

fn native_role(role: Role) -> NativeRole {
    match role {
        Role::Desktop => NativeRole::Desktop,
        Role::Cli => NativeRole::Cli,
        Role::Helper => NativeRole::Helper,
    }
}

impl CodeIdentity for TrustCode {
    fn check_static(&self, path: &Path, role: Role) -> bool {
        self.0.verify_static(path, native_role(role)).is_ok()
    }
    fn check_process(
        &self,
        process: &ProcessDetails,
        audit_token: Option<&[u32; 8]>,
        role: Role,
    ) -> bool {
        self.0
            .verify_guest(process.identity.pid, audit_token, native_role(role))
            .is_ok()
    }
}

/// The running channel and the listener whose socket it serves.
pub struct Running {
    _handle: pacer_desktop_native::channel::ChannelHandle,
    _listener: super::native_listener::NativeListener,
}

/// Starts the core-off channel when this build may serve one.
pub fn start(home: &Path, port: u16, version: &str) -> Option<Running> {
    #[cfg(feature = "test-seams")]
    if let Some(root) = std::env::var_os("PACER_TEST_SEAM_NATIVE_ROOT") {
        return match seam::start(Path::new(&root), home, port, version) {
            Ok(running) => Some(running),
            Err(error) => {
                eprintln!("pacer: native channel seam unavailable: {error}");
                None
            }
        };
    }
    let _ = (home, port, version);
    None
}

#[cfg(feature = "test-seams")]
mod seam {
    use super::*;
    use pacer_desktop_native::channel::{Channel, Config, Deny};
    use std::path::PathBuf;
    use std::sync::Arc;

    /// Every role is pinned to one executable path (`PACER_TEST_SEAM_NATIVE_PEER`).
    struct PathPins(Option<PathBuf>);
    impl CodeIdentity for PathPins {
        fn check_static(&self, path: &Path, _role: Role) -> bool {
            self.0.as_deref() == Some(path)
        }
        fn check_process(
            &self,
            process: &ProcessDetails,
            _token: Option<&[u32; 8]>,
            _role: Role,
        ) -> bool {
            self.0.as_deref() == Some(process.executable.as_path())
        }
    }

    pub(super) fn start(
        root: &Path,
        home: &Path,
        port: u16,
        version: &str,
    ) -> std::io::Result<Running> {
        let own = pacer_desktop_native::ProcessIdentity::own()
            .ok_or_else(|| std::io::Error::other("own process identity"))?;
        let process = super::super::native_trust::ProcessIdentity {
            pid: own.pid,
            boot_id: own.boot_id.clone(),
            birth: own.birth.clone(),
        };
        let listener =
            super::super::native_listener::NativeListener::bind_in(root, home, port, &process)?;
        let pins = std::env::var_os("PACER_TEST_SEAM_NATIVE_PEER")
            .map(PathBuf::from)
            .and_then(|p| p.canonicalize().ok());
        let mut config = Config::new(port, own, version);
        // The seam's service is the unsigned test build, so it has no code identity to check;
        // the pins above stand in for peers. Production must supply the real `verifyService`.
        config.verify_service = Box::new(|| true);
        let handle = Channel::start(
            listener.listener().try_clone()?,
            config,
            Arc::new(PathPins(pins)),
            Arc::new(Deny),
        )?;
        Ok(Running {
            _handle: handle,
            _listener: listener,
        })
    }
}
