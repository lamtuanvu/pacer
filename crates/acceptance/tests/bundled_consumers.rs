//! M3 N6a2: the consumers of the bundled plugins with the TypeScript core off. With a plugin's row
//! switched off (`plugins.disabled`) each consumer takes the branch TypeScript takes
//! (`test/fixtures/m3-n6/consumers.json`, from `scripts/m3-n6a2-fixtures.ts`). Sandbox homes only.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::fs;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn fixture(id: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test/fixtures/m3-n6/consumers.json");
    let all: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    all[id].clone()
}

/// A sandbox whose strategy switches `disabled` off.
fn off(disabled: &[&str]) -> (Sandbox, Service) {
    let plugins = if disabled.is_empty() {
        String::new()
    } else {
        format!("plugins:\n  disabled: [{}]\n", disabled.join(", "))
    };
    let sb = Sandbox::new(Opts {
        strategy_yaml: Some(format!("{STRATEGY}{plugins}")),
        ..Opts::core_off()
    });
    for name in [
        "ssh",
        "claude",
        "codex",
        "opencode",
        "launchctl",
        "systemctl",
    ] {
        sb.stub_script(name, "#!/bin/sh\nexit 127\n");
    }
    let service = sb.serve_ready();
    (sb, service)
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn error(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_ne!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["error"].clone()
}

#[test]
fn endpoint_discovery_says_no_plugin_provides_endpoints_while_pacer_endpoints_is_off() {
    let expected = fixture("pacer-endpoints");
    let (sb, service) = off(&["pacer-endpoints"]);
    let got = error(
        &sb,
        &service,
        "account.models",
        json!({"base_url": "http://127.0.0.1:9"}),
    );
    assert_eq!(
        got["code"], expected["endpointModels"]["error"]["code"],
        "{got}"
    );
    assert_eq!(
        got["message"], expected["endpointModels"]["error"]["message"],
        "{got}"
    );
    // On, the same call is answered (the server is unreachable, which is its own finding).
    let (sb, service) = off(&[]);
    let on = ok(
        &sb,
        &service,
        "account.models",
        json!({"base_url": "http://127.0.0.1:9"}),
    );
    assert_eq!(on["listed"], false, "{on}");
}

#[test]
fn the_host_check_fails_its_ssh_step_with_the_plugin_reason_while_an_ssh_plugin_is_off() {
    for id in ["pacer-ssh", "pacer-remote-caller"] {
        let expected = fixture(id)["sshAvailability"].clone();
        let (sb, service) = off(&[id]);
        ok(
            &sb,
            &service,
            "host.add",
            json!({"alias": "box", "ssh": "box"}),
        );
        let job = ok(&sb, &service, "host.check", json!({"alias": "box"}));
        let job = job["job"]["id"].as_str().unwrap().to_owned();
        let mut last = Value::Null;
        assert!(
            sb.wait_until(std::time::Duration::from_secs(15), || {
                last = ok(&sb, &service, "job.get", json!({"id": job}));
                last["state"] != "running"
            }),
            "{last}"
        );
        let report = ok(&sb, &service, "host.get", json!({"alias": "box"}));
        let ssh = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "ssh")
            .unwrap()
            .clone();
        assert_eq!(ssh["ok"], false, "{id}: {report}");
        assert_eq!(ssh["detail"], expected, "{id}: {report}");
    }
}

#[test]
fn the_assistant_executor_backend_is_unavailable_while_assistant_executor_is_off() {
    let (sb, service) = off(&["assistant-executor"]);
    let got = error(
        &sb,
        &service,
        "assistant.selftest",
        json!({"account": "claude"}),
    );
    assert_eq!(got["code"], "not_allowed", "{got}");
    assert_eq!(
        got["message"], "No plugin answers the assistant's executor backend.",
        "{got}"
    );
    // On, the check runs (here the agent CLI is a stub, so it records a failed check rather than refusing).
    let (sb, service) = off(&[]);
    let ran = ok(
        &sb,
        &service,
        "assistant.selftest",
        json!({"account": "claude"}),
    );
    assert_eq!(ran["account"], "claude", "{ran}");
}

#[test]
fn the_pacer_dev_workflows_cannot_start_while_pacer_dev_is_off() {
    let (sb, service) = off(&["pacer-dev"]);
    let listed = ok(&sb, &service, "workflow.list", json!({}));
    let dev: Vec<&Value> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            r["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("pacer-dev/"))
        })
        .collect();
    assert!(!dev.is_empty(), "{listed}");
    for row in &dev {
        assert_eq!(row["disabled"], true, "{row}");
    }
    let id = dev[0]["id"].as_str().unwrap();
    let got = error(
        &sb,
        &service,
        "run.start",
        json!({"workflow": id, "repo": sb.repo(), "brief": "fixture"}),
    );
    assert_eq!(got["code"], "not_allowed", "{got}");
    assert_eq!(
        got["message"],
        format!("workflow '{id}' cannot start: plugin 'pacer-dev' is disabled"),
        "{got}"
    );
    let (sb, service) = off(&[]);
    let listed = ok(&sb, &service, "workflow.list", json!({}));
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("pacer-dev/")))
            .all(|r| r["disabled"] == false),
        "{listed}"
    );
}

#[test]
fn the_pacer_dev_workflows_are_listed_but_do_not_start_while_the_strategy_cannot_be_read() {
    let (sb, service) = off(&[]);
    let before = ok(&sb, &service, "workflow.list", json!({}));
    let path = sb.pacer_home().join("strategy.yaml");
    fs::write(&path, "plugins:\n  disabled: [pacer-dev\nplanner: {{{\n").unwrap();
    // `listDefinitions` shows the stored rows and reads no plugin configuration.
    assert_eq!(ok(&sb, &service, "workflow.list", json!({})), before);
    let got = error(
        &sb,
        &service,
        "run.start",
        json!({"workflow": "pacer-dev/feature", "repo": sb.repo(), "brief": "fixture"}),
    );
    assert_eq!(got["code"], "internal", "{got}");
    assert!(
        got["message"]
            .as_str()
            .unwrap()
            .starts_with("invalid strategy "),
        "{got}"
    );
    assert_eq!(ok(&sb, &service, "run.list", json!({})), json!([]));
}
