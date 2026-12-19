//! `setup_stays_forwarded` forwards a work-grant caller only while the core runs. The core-off flag
//! is process-wide, so this file is its own test binary and holds one test.
#![allow(clippy::unwrap_used)]
use pacer_config_ops::setup_effects::setup_stays_forwarded;
use pacer_foundation::{Ctx, core_off};
use serde_json::json;
use std::collections::HashMap;

#[test]
fn a_work_grant_forwards_only_with_the_core_on() {
    let env = HashMap::from([("PACER_WORK_GRANT".to_owned(), "tok".to_owned())]);
    let granted = Ctx::with("/tmp/sw2-home".into(), "/tmp/sw2-pacer".into(), env, 1.0);
    let plain = Ctx::with(
        "/tmp/sw2-home".into(),
        "/tmp/sw2-pacer".into(),
        HashMap::new(),
        1.0,
    );
    for op in ["strategy.build", "executor.setup.candidates", "setup.init"] {
        core_off::set_off(false);
        assert!(
            setup_stays_forwarded(&granted, op, &json!({})),
            "{op} core on"
        );
        assert!(
            !setup_stays_forwarded(&plain, op, &json!({})),
            "{op} no grant"
        );
        core_off::set_off(true);
        assert!(
            !setup_stays_forwarded(&granted, op, &json!({})),
            "{op} core off"
        );
    }
    core_off::set_off(false);
    assert!(!setup_stays_forwarded(&granted, "task.get", &json!({})));
}
