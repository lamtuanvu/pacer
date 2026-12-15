//! Machine identity storage and the native `machine.*` operation handlers that `pacer-server` assembles into its registry.
pub mod capture_ops;
pub mod client_control;
pub mod client_ops;
pub mod machine_identity;
pub mod machine_ops;
pub mod notification_ops;

/// Test-build crash point named by `PACER_TEST_FAILPOINT`: the process exits when it reaches `name`.
/// A release build has no such code.
#[cfg(feature = "test-seams")]
pub(crate) fn failpoint(name: &str) {
    if std::env::var("PACER_TEST_FAILPOINT").as_deref() == Ok(name) {
        std::process::exit(86);
    }
}

#[cfg(not(feature = "test-seams"))]
pub(crate) fn failpoint(_name: &str) {}
