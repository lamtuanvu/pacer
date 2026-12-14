#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
#[path = "support/c5_oracle.rs"]
mod oracle;
#[test]
fn session_io_rejects_bad_traffic_and_never_retries_auth_as_owner() {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env(
        "PACER_ACCEPTANCE_PACER",
        &std::env::var("PACER_ACCEPTANCE_PACER").unwrap(),
    );
    let out = sb.run_on_path(
        oracle::bun().to_str().unwrap(),
        &[
            oracle::source("crates/acceptance/tests/support/c5_session_io.ts")
                .to_str()
                .unwrap(),
        ],
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("PASS:"), "{out:?}");
}
