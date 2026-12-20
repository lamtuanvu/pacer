//! M3 N6a2: what each consumer of a bundled plugin does while that plugin's row is off, against what
//! the TypeScript consumers did for the same strategy file (`scripts/m3-n6a2-fixtures.ts` writes
//! `test/fixtures/m3-n6/consumers.json`).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use pacer_foundation::Ctx;
use pacer_plugin_ops::bundled;
use serde_json::Value;
use std::path::PathBuf;

fn fixtures() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/m3-n6/consumers.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn ctx(disabled: &[Value]) -> (Ctx, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "pacer-consumers-{}-{}",
        std::process::id(),
        disabled.first().and_then(Value::as_str).unwrap_or("none")
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let ids: Vec<&str> = disabled.iter().filter_map(Value::as_str).collect();
    let plugins = if ids.is_empty() {
        String::new()
    } else {
        format!("plugins:\n  disabled: [{}]\n", ids.join(", "))
    };
    std::fs::write(
        dir.join("strategy.yaml"),
        format!("planner: claude-code\naccounts:\n  claude: {{kind: claude}}\nrunners:\n  claude-code: {{}}\n{plugins}"),
    )
    .unwrap();
    // The native sibling is present, as the fixture's `PACER_ASSISTANT_PACER_BIN` makes it.
    let bin = dir.join("pacer-assistant-pacer");
    std::fs::write(&bin, "").unwrap();
    let env = [(
        "PACER_ASSISTANT_PACER_BIN".to_owned(),
        bin.display().to_string(),
    )]
    .into();
    (Ctx::with(dir.clone(), dir.clone(), env, 0.0), dir)
}

const CONSUMERS: [&str; 10] = [
    "pacer-notify",
    "pacer-endpoints",
    "pacer-exec-direct",
    "pacer-exec-orca",
    "pacer-agent-session",
    "assistant-executor",
    "assistant-pacer",
    "pacer-ssh",
    "pacer-remote-caller",
    "pacer-dev",
];

#[test]
fn every_consumer_sees_a_disabled_row_as_the_typescript_one_did() {
    let fixtures = fixtures();
    for (name, scenario) in fixtures.as_object().unwrap() {
        let (ctx, dir) = ctx(scenario["disabled"].as_array().unwrap());
        // A call to the plugin: `plugin <id> is disabled`, or fine.
        for id in CONSUMERS {
            let expected = scenario["ping"][id]["error"]["message"].as_str();
            assert_eq!(
                bundled::unavailable(&ctx, id).as_deref(),
                expected,
                "{name}: {id}"
            );
            assert_eq!(
                bundled::call_gate(&ctx, id).err().map(|e| e.message),
                expected.map(str::to_owned),
                "{name}: {id} call"
            );
        }
        // Remote hosts: `pluginAvailabilityReason`.
        assert_eq!(
            bundled::ssh_unavailable_reason(&ctx).as_deref(),
            scenario["sshAvailability"].as_str(),
            "{name}: ssh"
        );
        // The assistant's backends: `replyProvider` (the pacer backend is compiled in, so only its switch counts).
        assert_eq!(
            bundled::is_on(&ctx, "assistant-executor"),
            !scenario["replyProviderExecutor"].is_null(),
            "{name}: executor reply"
        );
        assert_eq!(
            !bundled::is_disabled(&ctx, "assistant-pacer"),
            !scenario["replyProviderPacer"].is_null(),
            "{name}: pacer reply"
        );
        // Notifier discovery: `findAll("notifier")`.
        assert_eq!(
            bundled::is_on(&ctx, "pacer-notify"),
            !scenario["notifiers"].as_array().unwrap().is_empty(),
            "{name}: notifiers"
        );
        // Endpoint discovery and the agent-session capabilities call.
        assert_eq!(
            bundled::require(&ctx, "pacer-endpoints", bundled::NO_ENDPOINTS)
                .err()
                .map(|e| e.message),
            scenario["endpointModels"]["error"]["message"]
                .as_str()
                .map(str::to_owned),
            "{name}: endpoints"
        );
        assert_eq!(
            bundled::call_gate(&ctx, "pacer-agent-session")
                .err()
                .map(|e| e.message),
            scenario["agentSessionCapabilities"]["error"]["message"]
                .as_str()
                .map(str::to_owned),
            "{name}: agent session"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
