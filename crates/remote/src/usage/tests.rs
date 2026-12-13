#![allow(clippy::unwrap_used)]
use super::*;
struct Observation(f64);
impl HostRunner for Observation {
    fn run(&self, _: &HostTarget, _: &Op) -> Result<pacer_ssh::RunResult, pacer_ssh::SshError> {
        Ok(pacer_ssh::RunResult {
            code: 0,
            stdout: format!(
                "{}\n",
                json!({"timestamp":self.0,"rate_limits":{"primary":{"used_percent":25,"window_minutes":300}}})
            ),
            stderr: String::new(),
            timed_out: false,
            completed: true,
        })
    }
}
#[test]
fn two_hosts_keep_newest_and_only_invalidate_same_host_source_changes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1000.0,
    );
    let account = json!({"name":"codex","kind":"codex"});
    let target = HostTarget::new("box", "box").unwrap();
    let a = json!({"alias":"a","ssh":"a","accounts":{}});
    let b = json!({"alias":"b","ssh":"b","accounts":{}});
    let path = ctx.pacer_home.join("cache/remote-usage/codex.json");
    probe(&ctx, &a, &account, &Observation(200.0), &target);
    probe(&ctx, &b, &account, &Observation(100.0), &target);
    let cached: Value = read_json(&path).unwrap();
    assert_eq!(cached["reading"]["remoteHost"], "a");
    assert_eq!(cached["reading"]["capturedAt"], 200.0);
    let mut changed = a.clone();
    changed["ssh"] = "changed".into();
    probe(&ctx, &changed, &account, &Observation(50.0), &target);
    let cached: Value = read_json(&path).unwrap();
    assert_eq!(cached["reading"]["capturedAt"], 50.0);
    // Invalid version/shape/identity must never keep an otherwise newer cache.
    for field in ["version", "identity"] {
        let mut invalid = cached.clone();
        invalid[field] = Value::Null;
        write_json_atomic(&path, &invalid).unwrap();
        probe(&ctx, &changed, &account, &Observation(25.0), &target);
        let cached: Value = read_json(&path).unwrap();
        assert_eq!(cached["reading"]["capturedAt"], 25.0);
    }
}
