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
fn each_host_files_under_its_own_folder_and_the_ledger_keeps_the_newest() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1000.0,
    );
    let account =
        json!({"name":"codex","kind":"codex","source":"home","home":"~/.codex","usage":"quota"});
    let target = HostTarget::new("box", "box").unwrap();
    let a = json!({"alias":"a","ssh":"a","accounts":{}});
    let b = json!({"alias":"b","ssh":"b","accounts":{}});
    let hosts = json!({"a": a, "b": b});
    probe(&ctx, &a, &account, &Observation(200.0), &target);
    probe(&ctx, &b, &account, &Observation(100.0), &target);
    // The legacy per-account cache is never written.
    assert!(!ctx.pacer_home.join("cache/remote-usage").exists());
    let read = pacer_usage_ledger::read_account_ledger(&ctx, &account, &hosts);
    assert_eq!(read["remoteHost"], "a");
    assert_eq!(read["capturedAt"], 200.0);
    assert_eq!(read["source"], "session-log");
    assert_eq!(read["windows"][0]["name"], "5h");
    // An older observation of the same host changes nothing; a newer one replaces it.
    probe(&ctx, &a, &account, &Observation(50.0), &target);
    let read = pacer_usage_ledger::read_account_ledger(&ctx, &account, &hosts);
    assert_eq!(read["capturedAt"], 200.0);
    probe(&ctx, &b, &account, &Observation(300.0), &target);
    let read = pacer_usage_ledger::read_account_ledger(&ctx, &account, &hosts);
    assert_eq!(
        (read["remoteHost"].as_str(), read["capturedAt"].as_f64()),
        (Some("b"), Some(300.0))
    );
}
