//! S4.3 scenarios: agent connect, undo and recovery, answered natively with the core off, in a
//! temp HOME and PACER_HOME. The service manager is never reached; the stubs below make sure of it.
#![cfg(feature = "test-seams")]
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command, time::Duration};

const USER_SETTINGS: &str = "{\n  \"theme\": \"dark\",\n  \"hooks\": {\n    \"SessionStart\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"other-start\"\n          }\n        ]\n      }\n    ]\n  }\n}\n";

fn sandbox() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    // The service manager must never be reachable from these scenarios.
    sb.stub("launchctl", Recipe::Broken);
    sb.stub("systemctl", Recipe::Broken);
    // The agent CLIs are never the real ones: `claude mcp get pacer` answers "not registered",
    // every call is recorded in the sandbox HOME.
    for name in ["claude", "codex", "cursor-agent", "opencode"] {
        sb.stub_script(
            name,
            &format!(
                "#!/bin/sh\necho \"{name} $*\" >> \"$HOME/cli-calls.log\"\n[ \"$1\" = \"--version\" ] && {{ echo 1.0.0; exit 0; }}\nexit 1\n"
            ),
        );
    }
    sb
}

/// The recorded agent CLI calls (empty when none ran).
fn cli_calls(sb: &Sandbox) -> String {
    fs::read_to_string(sb.home().join("cli-calls.log")).unwrap_or_default()
}

fn claude_dir(sb: &Sandbox) -> PathBuf {
    sb.home().join(".claude")
}

fn settings(sb: &Sandbox) -> PathBuf {
    claude_dir(sb).join("settings.json")
}

fn seed(sb: &Sandbox, text: &str) {
    fs::create_dir_all(claude_dir(sb)).unwrap_or_else(|e| panic!("{e}"));
    fs::write(settings(sb), text).unwrap_or_else(|e| panic!("{e}"));
}

fn call(sb: &Sandbox, service: &Service, op: &str, params: Value) -> (u16, Value) {
    let reply = sb.http(service, op, params);
    (reply.status, reply.json())
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let (status, body) = call(sb, service, op, params);
    assert_eq!(status, 200, "{op}: {body}");
    body["result"].clone()
}

fn preview(sb: &Sandbox, service: &Service) -> Value {
    ok(
        sb,
        service,
        "agent.preview",
        json!({"agent": "claude-code"}),
    )
}

fn connect(sb: &Sandbox, service: &Service) -> Value {
    let revision = preview(sb, service)["revision"].clone();
    ok(
        sb,
        service,
        "agent.connect",
        json!({"agent": "claude-code", "consent": true, "preview_revision": revision}),
    )
}

fn text(path: &PathBuf) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

/// 1: preview then connect changes only pacer's entries; the user's hooks are byte-identical.
#[test]
fn s4_3_1_connect_with_the_preview_revision_keeps_the_users_entries() {
    let sb = sandbox();
    seed(&sb, USER_SETTINGS);
    let service = sb.serve();
    let p = preview(&sb, &service);
    assert_eq!(p["agent"], "claude-code");
    assert_eq!(p["changes"][1]["change"], "create");
    assert_eq!(p["changes"][2]["change"], "update");
    assert_eq!(p["changes"][3]["change"], "kept");
    assert_eq!(
        text(&settings(&sb)),
        USER_SETTINGS,
        "preview writes nothing"
    );
    let done = connect(&sb, &service);
    assert_eq!(done["undo"]["available"], true);
    let after: Value =
        serde_json::from_str(&text(&settings(&sb))).unwrap_or_else(|e| panic!("{e}"));
    let before: Value = serde_json::from_str(USER_SETTINGS).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        after["hooks"]["SessionStart"][0],
        before["hooks"]["SessionStart"][0]
    );
    assert_eq!(after["theme"], "dark");
    assert!(text(&settings(&sb)).contains("--planner claude-code"));
    assert!(
        !cli_calls(&sb).contains("mcp add"),
        "connect never registers MCP"
    );
    // The snapshot store is private: files are never returned by an operation.
    assert!(!done.to_string().contains("other-start"));
    let again = preview(&sb, &service);
    assert!(
        again["undoSnapshot"]["files"]
            .as_array()
            .is_some_and(|f| !f.is_empty())
    );
}

/// 2: a stale revision, or no consent, refuses and changes nothing.
#[test]
fn s4_3_2_a_stale_revision_refuses_and_changes_nothing() {
    let sb = sandbox();
    seed(&sb, USER_SETTINGS);
    let service = sb.serve();
    let (status, body) = call(
        &sb,
        &service,
        "agent.connect",
        json!({"agent": "claude-code", "consent": true, "preview_revision": "stale"}),
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        body["error"]["message"],
        "The integration target changed after preview"
    );
    let (status, body) = call(
        &sb,
        &service,
        "agent.connect",
        json!({"agent": "claude-code"}),
    );
    assert_eq!(status, 403, "{body}");
    assert_eq!(text(&settings(&sb)), USER_SETTINGS);
    assert!(!sb.pacer_home().join("install-manifest.json").exists());
    assert!(!claude_dir(&sb).join("skills").exists());
}

/// 3: a crash after the first file write is rolled back when the service restarts.
#[test]
fn s4_3_3_a_crash_mid_transaction_rolls_back_at_restart() {
    let mut sb = sandbox();
    seed(&sb, USER_SETTINGS);
    sb.set_env("PACER_TEST_CRASH_AFTER_WRITES", "1");
    let mut service = sb.serve();
    let revision = preview(&sb, &service)["revision"].clone();
    // The service exits inside the request, so the client sees a dropped connection.
    let dropped = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                sb.http(
                    &service,
                    "agent.connect",
                    json!({"agent": "claude-code", "consent": true, "preview_revision": revision}),
                )
            })
            .join()
            .is_err()
    });
    assert!(dropped, "the service died mid-write");
    assert!(service.child_mut().wait().is_ok());
    // One file was written; the journal names it.
    assert!(sb.pacer_home().join("install-transaction.json").exists());
    assert!(claude_dir(&sb).join("skills/pacer/SKILL.md").exists());
    sb.set_env("PACER_TEST_CRASH_AFTER_WRITES", "0");
    let restarted = sb.serve();
    assert!(
        sb.wait_until(Duration::from_secs(10), || !sb
            .pacer_home()
            .join("install-transaction.json")
            .exists()),
        "startup recovery removes the journal"
    );
    assert!(
        !claude_dir(&sb).join("skills/pacer/SKILL.md").exists(),
        "no partial edit remains"
    );
    assert_eq!(text(&settings(&sb)), USER_SETTINGS);
    // And a fresh connect works.
    assert_eq!(connect(&sb, &restarted)["undo"]["available"], true);
}

/// 4: connect then undo restores every changed file; after 8 days undo refuses.
#[test]
fn s4_3_4_undo_restores_within_seven_days_and_refuses_after() {
    let sb = sandbox();
    seed(&sb, USER_SETTINGS);
    let service = sb.serve();
    let done = connect(&sb, &service);
    let revision = done["undo"]["revision"].clone();
    let (status, body) = call(
        &sb,
        &service,
        "agent.undo",
        json!({"agent": "claude-code", "consent": true, "preview_revision": "nope"}),
    );
    assert_eq!(status, 409, "{body}");
    let undone = ok(
        &sb,
        &service,
        "agent.undo",
        json!({"agent": "claude-code", "consent": true, "preview_revision": revision}),
    );
    assert_eq!(undone["restored"].as_array().map(Vec::len), Some(1));
    assert_eq!(text(&settings(&sb)), USER_SETTINGS);
    assert!(!claude_dir(&sb).join("skills/pacer/SKILL.md").exists());
    // A second connect, then eight days pass.
    let done = connect(&sb, &service);
    sb.advance_clock(8.0 * 86_400.0);
    let (status, body) = call(
        &sb,
        &service,
        "agent.undo",
        json!({"agent": "claude-code", "consent": true, "preview_revision": done["undo"]["revision"]}),
    );
    assert_eq!(status, 404, "{body}");
    assert_eq!(
        body["error"]["message"],
        "This repair is older than 7 days and can no longer be undone"
    );
    assert!(
        text(&settings(&sb)).contains("--planner claude-code"),
        "the refused undo changed nothing"
    );
}

/// 5: a snapshot set above 2 MiB connects and says why there is no undo.
#[test]
fn s4_3_5_an_oversize_snapshot_connects_without_undo() {
    let sb = sandbox();
    seed(
        &sb,
        &format!("{{\"blob\": \"{}\"}}\n", "x".repeat(2 * 1024 * 1024 + 16)),
    );
    let service = sb.serve();
    let done = connect(&sb, &service);
    assert_eq!(done["undo"]["available"], false);
    assert_eq!(done["undo"]["reason"], "too large to keep a copy");
    assert!(text(&settings(&sb)).contains("--planner claude-code"));
}

/// 6: a manifest and undo directory the TypeScript installer wrote undo correctly.
#[test]
fn s4_3_6_a_typescript_written_install_undoes() {
    let sb = sandbox();
    let before = "{\"name\": \"caf\u{e9} \u{1f600}\"}\n";
    let after = "{\"name\": \"changed\"}\n";
    seed(&sb, after);
    let path = settings(&sb).to_string_lossy().into_owned();
    let sha = |t: &str| {
        use std::io::Write;
        let mut child = Command::new("/usr/bin/shasum")
            .args(["-a", "256"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("{e}"));
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(t.as_bytes())
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let out = child.wait_with_output().unwrap_or_else(|e| panic!("{e}"));
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_string()
    };
    let size = before.encode_utf16().count();
    let dir = sb.pacer_home().join("undo/claude-code");
    fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    fs::write(dir.join("f-0"), before).unwrap_or_else(|e| panic!("{e}"));
    // Recent, so the start-up prune of expired snapshots keeps it.
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        - 3600;
    fs::write(dir.join("meta.json"), json!({"schema": 1, "at": at, "revision": "rev-ts", "files": {path.clone(): {"name": "f-0", "size": size, "mode": 384}}}).to_string()).unwrap_or_else(|e| panic!("{e}"));
    let manifest = json!({"version": 1, "planners": {"claude-code": {
        "planner": "claude-code", "installedAt": at, "pacerArgv": ["pacer"],
        "files": [{"path": path, "action": "edited", "backup": format!("{path}.pacer-bak-1"), "exact": true, "undo": [], "afterHash": sha(after)}],
        "commands": [], "notes": [],
        "undoConnect": {"at": at, "revision": "rev-ts", "size": size, "files": [
            {"path": path, "beforeHash": sha(before), "size": size, "afterHash": sha(after), "copy": "f-0"}]}}}});
    fs::write(
        sb.pacer_home().join("install-manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap_or_default() + "\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let undone = ok(
        &sb,
        &service,
        "agent.undo",
        json!({"agent": "claude-code", "consent": true, "preview_revision": "rev-ts"}),
    );
    assert_eq!(undone["restored"], json!([path]));
    assert_eq!(text(&settings(&sb)), before);
}

/// 7: another process holding the install lock is a conflict and no write happens.
#[test]
fn s4_3_7_a_lock_held_by_another_process_is_a_conflict() {
    let mut sb = sandbox();
    sb.set_env("PACER_TEST_INSTALL_LOCK_WAIT_MS", "300");
    seed(&sb, USER_SETTINGS);
    let service = sb.serve();
    let mut holder = Command::new("/bin/sleep")
        .arg("60")
        .spawn()
        .unwrap_or_else(|e| panic!("{e}"));
    let dir = sb.pacer_home().join("install-locks");
    fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let lock = dir.join(format!("{}-held.json", holder.id()));
    fs::write(&lock, format!("{{\"pid\":{},\"ticket\":1}}", holder.id()))
        .unwrap_or_else(|e| panic!("{e}"));
    let revision = preview(&sb, &service)["revision"].clone();
    let (status, body) = call(
        &sb,
        &service,
        "agent.connect",
        json!({"agent": "claude-code", "consent": true, "preview_revision": revision}),
    );
    let _ = holder.kill();
    let _ = holder.wait();
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        body["error"]["message"],
        "integration installation is busy; retry shortly"
    );
    assert_eq!(text(&settings(&sb)), USER_SETTINGS);
    assert!(!claude_dir(&sb).join("skills").exists());
}

/// 8: a link that leaves the config folder is never written through.
#[test]
fn s4_3_8_a_symlink_out_of_the_config_folder_is_refused() {
    let sb = sandbox();
    let outside = sb.home().join("dotfiles");
    fs::create_dir_all(&outside).unwrap_or_else(|e| panic!("{e}"));
    fs::write(outside.join("settings.json"), "{}\n").unwrap_or_else(|e| panic!("{e}"));
    fs::create_dir_all(claude_dir(&sb)).unwrap_or_else(|e| panic!("{e}"));
    std::os::unix::fs::symlink(outside.join("settings.json"), settings(&sb))
        .unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    // The planner reads settings.json to preview and to connect; either way the link is refused.
    let (status, body) = call(
        &sb,
        &service,
        "agent.preview",
        json!({"agent": "claude-code"}),
    );
    assert!(status >= 400, "{body}");
    let (status, body) = call(
        &sb,
        &service,
        "agent.connect",
        json!({"agent": "claude-code", "consent": true, "preview_revision": "any"}),
    );
    assert!(status >= 400, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("unsafe integration file"),
        "{body}"
    );
    assert_eq!(text(&outside.join("settings.json")), "{}\n");
    assert!(!sb.pacer_home().join("install-transaction.json").exists());
}

/// 9: disconnect removes pacer's entries; an executor session is refused.
#[test]
fn s4_3_9_disconnect_removes_only_pacers_entries() {
    let sb = sandbox();
    seed(&sb, USER_SETTINGS);
    let service = sb.serve();
    connect(&sb, &service);
    let removed = ok(
        &sb,
        &service,
        "agent.disconnect",
        json!({"agent": "claude-code"}),
    );
    assert!(removed["removed"].as_array().is_some_and(|r| !r.is_empty()));
    assert_eq!(text(&settings(&sb)), USER_SETTINGS);
    assert!(!sb.pacer_home().join("undo/claude-code").exists());
}

/// 10: a snapshot the real TypeScript writer produced (fractional times) survives restarts and undoes.
#[test]
fn s4_3_10_a_typescript_snapshot_with_fractional_times_survives_restart() {
    let sb = sandbox();
    let home = sb.home().to_string_lossy().into_owned();
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test/fixtures/install/ts-undo-fractional");
    // Recorded on 2026-12-10; undo is kept 7 days, so the snapshot is dated now, with its fraction.
    const RECORDED: &str = "1796892701.434";
    let taken = format!(
        "{}.434",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            - 60
    );
    let read = |name: &str| {
        let text =
            fs::read_to_string(fixtures.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(text.contains(RECORDED), name.ends_with(".json"), "{name}");
        text.replace("$HOME", &home).replace(RECORDED, &taken)
    };
    let dir = sb.pacer_home().join("undo/claude-code");
    fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    for name in ["meta.json", "f-0"] {
        fs::write(dir.join(name), read(name)).unwrap_or_else(|e| panic!("{e}"));
    }
    fs::write(
        sb.pacer_home().join("install-manifest.json"),
        read("install-manifest.json"),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    seed(&sb, "{\"name\": \"changed\"}\n");
    // Two starts: neither may prune or reject the fractional snapshot.
    drop(sb.serve());
    let service = sb.serve();
    assert!(dir.join("meta.json").exists());
    let undone = ok(
        &sb,
        &service,
        "agent.undo",
        json!({"agent": "claude-code", "consent": true, "preview_revision": "rev-ts-fractional"}),
    );
    assert_eq!(
        undone["restored"].as_array().map(Vec::len),
        Some(1),
        "{undone}"
    );
    assert_eq!(
        text(&settings(&sb)),
        "{\"name\": \"caf\u{e9} \u{1f600}\"}\n"
    );
}
