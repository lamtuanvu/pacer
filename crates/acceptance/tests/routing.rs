//! S1.6 scenarios: routing, classification and previews with the core off.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, time::Duration};

const TWO: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\n  cursor: {kind: cursor}\nrunners:\n  codex: {}\n  cursor: {}\nrouting:\n  - default: [codex]\n";

fn serve(sb: &mut Sandbox) -> Service {
    let service = sb.serve();
    assert!(
        sb.wait_until(Duration::from_secs(90), || !sb.core_skips().is_empty()),
        "the status timer's first refresh did not run"
    );
    sb.allow_core_reach("plugin core link");
    service
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

#[test]
fn smoke() {
    let mut sb = Sandbox::new(Opts::core_off());
    fs::write(sb.pacer_home().join("strategy.yaml"), TWO).unwrap();
    let service = sb.serve();
    let r = ok(&sb, &service, "routing.route", json!({}));
    eprintln!("ROUTE {r}");
    let r = ok(&sb, &service, "routing.status", json!({}));
    eprintln!("STATUS {r}");
}
