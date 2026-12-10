//! S1.3 scenarios: the supervised runtime scheduler inside `pacer serve` (design §3.2).
//! P4 and the seam halves of Q5 and P6 need `--features test-seams`.
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn off() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    // `service.status` asks the service manager; never let it reach the real one.
    sb.stub("launchctl", Recipe::Broken);
    sb.stub("systemctl", Recipe::Broken);
    sb
}

fn runtime(sb: &Sandbox, service: &Service) -> Value {
    let reply = sb.http_raw(service, "GET", "/health");
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["runtime"].clone()
}

fn health_file(sb: &Sandbox) -> Value {
    std::fs::read(sb.pacer_home().join("state/background-worker.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

#[test]
fn health_shows_the_runtime_in_health_and_service_status() {
    use std::os::unix::fs::PermissionsExt;
    let sb = off();
    let service = sb.serve();
    let health = runtime(&sb, &service);
    assert_eq!(health["state"], "running", "{health}");
    assert_eq!(health["pid"], service.pid);
    assert!(health["loops"].is_object(), "{health}");
    let file = sb.pacer_home().join("state/background-worker.json");
    assert!(
        sb.wait_until(Duration::from_secs(10), || health_file(&sb)["state"]
            == "running"),
        "{}",
        health_file(&sb)
    );
    assert_eq!(health_file(&sb)["pid"], service.pid);
    let mode = |path: &std::path::Path| {
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0)
    };
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(&sb.pacer_home().join("state")), 0o700);
    assert_eq!(mode(&sb.pacer_home().join("run/runtime.lock")), 0o600);
    assert_eq!(mode(&sb.pacer_home().join("run")), 0o700);
    // `service.status` reports the same, over HTTP and over stdio (from the file).
    let reply = sb.http(&service, "service.status", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let status = &reply.json()["result"];
    assert_eq!(status["running"], false, "{status}");
    assert_eq!(status["runtime"]["state"], "running", "{status}");
    assert_eq!(status["runtime"]["pid"], service.pid, "{status}");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("service.status", json!({}));
    assert_eq!(reply["result"]["runtime"]["pid"], service.pid, "{reply}");
    assert_eq!(rpc.finish(), Some(0));
}

/// Q5: a second `serve` on the same home runs no loops; it takes over when the first exits.
#[test]
fn a_second_serve_on_the_same_home_runs_no_loops_until_the_first_exits() {
    let sb = off();
    let mut first = sb.serve();
    let second = sb.serve();
    assert_eq!(runtime(&sb, &first)["state"], "running");
    let standby = runtime(&sb, &second);
    assert_eq!(standby["state"], "standby", "{standby}");
    // The standby process never writes the owner's health file.
    assert!(
        sb.wait_until(Duration::from_secs(10), || health_file(&sb)["pid"]
            == first.pid)
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(health_file(&sb)["pid"], first.pid);
    assert!(first.terminate(Duration::from_secs(6)).is_some());
    assert!(
        sb.wait_until(Duration::from_secs(20), || {
            runtime(&sb, &second)["state"] == "running"
        }),
        "the standby serve did not take over: {}",
        runtime(&sb, &second)
    );
    assert!(sb.wait_until(Duration::from_secs(10), || {
        health_file(&sb)["pid"] == second.pid && health_file(&sb)["state"] == "running"
    }));
}

/// Takeover after a crash: SIGKILL gives the dying serve no chance to clean up; the kernel
/// drops the lease, the standby takes over, and until then health reads as stale.
#[test]
fn a_standby_takes_over_after_the_owner_is_killed() {
    let sb = off();
    let mut first = sb.serve();
    let second = sb.serve();
    assert_eq!(runtime(&sb, &first)["state"], "running");
    assert_eq!(runtime(&sb, &second)["state"], "standby");
    assert!(
        sb.wait_until(Duration::from_secs(10), || health_file(&sb)["pid"]
            == first.pid)
    );
    assert!(first.kill_hard(Duration::from_secs(5)).is_some());
    assert!(
        sb.wait_until(Duration::from_secs(20), || {
            runtime(&sb, &second)["state"] == "running"
        }),
        "the standby serve did not take over: {}",
        runtime(&sb, &second)
    );
    assert!(sb.wait_until(Duration::from_secs(10), || {
        health_file(&sb)["pid"] == second.pid && health_file(&sb)["state"] == "running"
    }));
}

/// A killed sole owner leaves `running` in its file; a reader must see it as stale.
#[test]
fn health_of_a_killed_owner_reads_as_stale() {
    let sb = off();
    let mut only = sb.serve();
    assert!(
        sb.wait_until(Duration::from_secs(10), || health_file(&sb)["state"]
            == "running")
    );
    assert!(only.kill_hard(Duration::from_secs(5)).is_some());
    assert_eq!(health_file(&sb)["state"], "running");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("service.status", json!({}));
    assert_eq!(reply["result"]["runtime"]["state"], "stale", "{reply}");
    assert_eq!(reply["result"]["runtime"]["stale"], true, "{reply}");
    assert_eq!(rpc.finish(), Some(0));
}

/// P6 (the part S1.3 can show): SIGTERM stops `serve` within 6 s and frees the lease.
#[test]
fn sigterm_stops_serve_within_six_seconds_and_frees_the_lease() {
    let sb = off();
    let mut service = sb.serve();
    assert_eq!(runtime(&sb, &service)["state"], "running");
    let started = Instant::now();
    let status = service.terminate(Duration::from_secs(6));
    assert!(status.is_some(), "serve still running 6 s after SIGTERM");
    assert!(started.elapsed() < Duration::from_secs(6));
    assert_eq!(health_file(&sb)["state"], "stopped", "{}", health_file(&sb));
    // The lease went with it: the next serve runs the loops at once.
    let next = sb.serve();
    assert_eq!(runtime(&sb, &next)["state"], "running");
}

#[cfg(feature = "test-seams")]
mod seams {
    use super::*;

    fn probe(sb: &Sandbox, service: &Service) -> Value {
        runtime(sb, service)["loops"]["probe"].clone()
    }

    /// P4: a loop panics once: health shows `backoff`, then `ok`; requests stay fast throughout.
    #[test]
    fn a_loop_that_panics_once_backs_off_then_recovers_and_requests_stay_fast() {
        let mut sb = off();
        sb.seam_probe("panic=1,every_ms=100");
        let service = sb.serve();
        let mut seen = Vec::<String>::new();
        let mut slowest = Duration::ZERO;
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            let state = probe(&sb, &service)["state"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if seen.last() != Some(&state) {
                seen.push(state.clone());
            }
            // `task.get` is not native core-off before S1.1; until it is, a native op stands in.
            let asked = Instant::now();
            let reply = sb.http(&service, "version.get", json!({}));
            slowest = slowest.max(asked.elapsed());
            assert_eq!(reply.status, 200, "{}", reply.body);
            if state == "ok" && seen.iter().any(|s| s == "backoff") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            seen.iter().any(|s| s == "backoff") && seen.last().map(String::as_str) == Some("ok"),
            "probe states: {seen:?}"
        );
        let probe = probe(&sb, &service);
        assert_eq!(probe["restarts"], 1, "{probe}");
        assert_eq!(
            probe["lastError"], "panicked: seam: probe panics",
            "{probe}"
        );
        assert!(
            slowest < Duration::from_millis(100),
            "slowest request: {slowest:?}"
        );
        // The service survived the panic.
        assert_eq!(runtime(&sb, &service)["state"], "running");
    }

    /// Q5 seam half: the standby serve never ticks the loop the owner runs.
    #[test]
    fn the_standby_serve_never_ticks_a_loop() {
        let mut sb = off();
        sb.seam_probe("every_ms=50");
        let first = sb.serve();
        let second = sb.serve();
        assert!(sb.wait_until(Duration::from_secs(10), || {
            probe(&sb, &first)["ticks"].as_u64().unwrap_or(0) >= 5
        }));
        let standby = probe(&sb, &second);
        assert_eq!(standby["ticks"], 0, "{standby}");
        assert_eq!(runtime(&sb, &second)["state"], "standby");
    }

    /// P6 seam half: a tick that ignores shutdown is abandoned; serve still exits within 6 s.
    #[test]
    fn a_tick_that_ignores_sigterm_does_not_hold_serve_past_six_seconds() {
        let mut sb = off();
        sb.seam_probe("hang=60,deadline_ms=300");
        let mut service = sb.serve();
        assert!(
            sb.wait_until(Duration::from_secs(10), || probe(&sb, &service)["state"]
                == "overrun"),
            "{}",
            probe(&sb, &service)
        );
        assert_eq!(probe(&sb, &service)["overruns"], 1);
        let started = Instant::now();
        assert!(
            service.terminate(Duration::from_secs(6)).is_some(),
            "serve still running 6 s after SIGTERM"
        );
        assert!(started.elapsed() < Duration::from_secs(6));
        let file = health_file(&sb);
        assert_eq!(file["state"], "stopped", "{file}");
        assert_eq!(file["loops"]["probe"]["state"], "stopped", "{file}");
    }
}
