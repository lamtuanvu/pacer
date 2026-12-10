//! S2.1 scenarios: the endpoint store is answered natively with the core off, and a recording
//! `security` stub is first on `PATH` so nothing can reach a real Keychain.
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

const KEY: &str = "sk-endpoint-0123456789SECRET";
const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://example.test/v1\n      key: file\n      models: [{id: m1, context: 1000, output: 100, tools: true}, {id: m2, context: 1000, output: 100, tools: true}]\nrunners:\n  claude-code: {}\n  \"opencode#ep\": {model: pacer-ep/m1}\nrouting:\n  - default: [claude-code]\n";

fn security_stub(sb: &Sandbox) -> std::path::PathBuf {
    let log = sb.scratch("security-log").join("calls");
    sb.stub_script(
        "security",
        &format!("#!/bin/sh\necho \"$*\" >> \"{}\"\nexit 44\n", log.display()),
    );
    log
}

/// S2.1 scenario 4: `runner.set` on an endpoint runner re-renders `opencode.json`, with the core
/// off, and nothing is reported as a core-link skip because of it. The key file is the only file
/// holding the key; the Keychain stub is never called for a file key.
#[test]
fn runner_set_renders_the_opencode_config_without_a_core_link() {
    let mut sb = Sandbox::new(Opts::core_off());
    let log = security_stub(&sb);
    let home = sb.pacer_home();
    fs::create_dir_all(home.join("secrets")).unwrap_or_else(|e| panic!("{e}"));
    fs::set_permissions(home.join("secrets"), fs::Permissions::from_mode(0o700))
        .unwrap_or_else(|e| panic!("{e}"));
    fs::write(home.join("secrets/ep.key"), KEY).unwrap_or_else(|e| panic!("{e}"));
    fs::set_permissions(
        home.join("secrets/ep.key"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    fs::write(home.join("strategy.yaml"), STRATEGY).unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    assert!(
        sb.wait_until(Duration::from_secs(90), || !sb.core_skips().is_empty()),
        "the status timer's first refresh did not run"
    );
    sb.allow_core_reach("plugin core link");
    let skips_before = sb.core_skips();
    let config = home.join("opencode/opencode.json");
    assert!(!config.exists());

    let call = |op: &str, params: Value| {
        let reply = sb.http(&service, op, params);
        assert_eq!(reply.status, 200, "{op}: {}", reply.body);
        reply.json()["result"].clone()
    };
    call(
        "runner.set",
        json!({"id": "opencode#ep", "model": "pacer-ep/m2"}),
    );
    assert!(
        fs::read_to_string(home.join("strategy.yaml"))
            .unwrap_or_default()
            .contains("pacer-ep/m2")
    );
    let first: Value = serde_json::from_slice(&fs::read(&config).unwrap_or_else(|e| panic!("{e}")))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        first["provider"]["pacer-ep"]["options"]["apiKey"],
        "{env:PACER_KEY_EP}"
    );
    assert_eq!(
        first["provider"]["pacer-ep"]["models"]["m2"]["limit"]["context"],
        1000
    );
    assert_eq!(
        fs::metadata(&config)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0),
        0o600
    );

    // A later strategy edit shows up on the next endpoint-affecting write.
    let edited = STRATEGY.replace("example.test", "other.test");
    fs::write(home.join("strategy.yaml"), edited).unwrap_or_else(|e| panic!("{e}"));
    call(
        "runner.set",
        json!({"id": "opencode#ep", "model": "pacer-ep/m1"}),
    );
    let second = fs::read_to_string(&config).unwrap_or_default();
    assert!(second.contains("https://other.test/v1"), "{second}");

    assert_eq!(
        sb.core_skips(),
        skips_before,
        "the render must not need the core link"
    );
    // The key sits in its own file and nowhere else under the home.
    let mut stack = vec![home.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path != home.join("secrets/ep.key") {
                let bytes = fs::read(&path).unwrap_or_default();
                assert!(
                    !String::from_utf8_lossy(&bytes).contains(KEY),
                    "key leaked into {}",
                    path.display()
                );
            }
        }
    }
    assert!(
        !log.exists(),
        "a file key must not call security: {:?}",
        fs::read_to_string(&log)
    );
}
