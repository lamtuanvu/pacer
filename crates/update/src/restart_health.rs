//! TS restartAroundWork's manager-matching health and expected-version wait.
use pacer_foundation::Ctx;
use pacer_install::service::Service;
use std::time::{Duration, Instant};

pub(crate) const WARNING: &str = "the restarted service did not pass its health check; running work stays on its current runners";

pub(crate) fn wait_for_service(
    svc: &Service<'_>,
    expected: &str,
    wait: Duration,
    version: &mut dyn FnMut() -> Option<String>,
) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        if svc
            .status(Duration::from_secs(2))
            .is_ok_and(|s| s.running && s.healthy && s.pid.is_some())
            && version().as_deref() == Some(expected)
        {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(250)));
    }
}

/// Called only after unauthenticated health matched the manager's PID. Never redirect a token.
pub(crate) fn version(ctx: &Ctx, port: u16) -> Option<String> {
    let token = std::fs::read_to_string(ctx.pacer_home.join("token")).ok()?;
    let agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(2)))
        .build()
        .new_agent();
    let mut response = agent
        .post(format!("http://127.0.0.1:{port}/v3/ops/version.get"))
        .header("authorization", &format!("Bearer {}", token.trim()))
        .header("content-type", "application/json")
        .send(b"{}".as_slice())
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(65536)
        .read_to_vec()
        .ok()?;
    let body: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    body["result"]["pacer"].as_str().map(str::to_owned)
}
