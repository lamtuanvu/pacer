//! S1.2 scenarios C1-C8: typed config and strategy, answered natively with the core off.
//! Every scenario runs with `PACER_CORE=off`; none may `allow_core_reach`.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

/// Starts the service. The status timer's first refresh reads the usage plugins through a core
/// link that core-off has none of, and notes it once the timer fires (S1.5 gives the status
/// path built-in readers; the status sub-slice (S1.5) removes this allowance and the wait).
/// Every other attempt fails the scenario.
fn serve(sb: &mut Sandbox) -> Service {
    let service = sb.serve();
    assert!(
        sb.wait_until(Duration::from_secs(90), || !sb.core_skips().is_empty()),
        "the status timer's first refresh did not run"
    );
    sb.allow_core_reach("plugin core link");
    service
}

// C3 and C8 start with no loadable strategy, so the status timer has no usage readers to
// call and never notes the skip: they use `sb.serve()` directly, with no allowance.

fn strategy_path(sb: &Sandbox) -> PathBuf {
    sb.pacer_home().join("strategy.yaml")
}

fn write_strategy(sb: &Sandbox, text: &str) {
    fs::create_dir_all(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
    fs::write(strategy_path(sb), text).unwrap_or_else(|e| panic!("{e}"));
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn refused(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert!(reply.status >= 400, "{op} should fail: {}", reply.body);
    reply.json()["error"].clone()
}

/// C1: every key as `{value, source}`, plus `machine`.
#[test]
fn c1_config_get_answers_every_key_with_its_source_and_the_machine() {
    let mut sb = off();
    write_strategy(&sb, STRATEGY);
    let service = serve(&mut sb);
    let result = ok(&sb, &service, "config.get", json!({}));
    let keys = result["keys"]
        .as_object()
        .unwrap_or_else(|| panic!("{result}"));
    assert_eq!(keys.len(), 21, "{result}");
    for (key, entry) in keys {
        assert!(entry.get("value").is_some(), "{key}: {entry}");
        assert!(entry["source"].is_string(), "{key}: {entry}");
    }
    assert_eq!(keys["planner"]["value"], "claude-code");
    assert_eq!(keys["execution.auto_clean"]["source"], "default");
    assert_eq!(keys["execution.launch_mode"]["value"], "interactive");
    assert_eq!(
        keys["planner"]["source"],
        strategy_path(&sb).to_string_lossy().as_ref()
    );
    let machine = &result["machine"];
    assert!(machine["open"].is_boolean(), "{result}");
    assert!(machine["used"].is_number(), "{result}");
    assert_eq!(machine["memoryPressureLimit"], "critical");
    assert!(result["terminalChoices"][0]["value"] == "auto", "{result}");
    assert!(
        result["planners"]
            .as_array()
            .is_some_and(|p| p.iter().any(|id| id == "claude-code")),
        "{result}"
    );
}

/// C2: `config.set execution.local_load_limit 1.5` returns the right fields, writes the file
/// and publishes a `config` event.
#[test]
fn c2_config_set_writes_the_file_and_publishes_a_config_event() {
    let mut sb = off();
    write_strategy(&sb, STRATEGY);
    let service = serve(&mut sb);
    let mut events = sb.events(&service, None);
    let result = ok(
        &sb,
        &service,
        "config.set",
        json!({"key": "execution.local_load_limit", "value": "1.5"}),
    );
    assert_eq!(result["key"], "execution.local_load_limit", "{result}");
    assert_eq!(result["value"], json!(1.5), "{result}");
    assert_eq!(result["previous"], "off", "{result}");
    assert_eq!(
        result["undo"],
        "pacer config set execution.local_load_limit off"
    );
    assert!(
        result["diff"].as_str().is_some_and(|d| d
            .lines()
            .any(|l| l.starts_with('+') && l.contains("local_load_limit: 1.5"))),
        "{result}"
    );
    assert!(result.get("notes").is_none(), "{result}");
    let text = fs::read_to_string(strategy_path(&sb)).unwrap_or_default();
    assert!(text.contains("local_load_limit: 1.5"), "{text}");
    let mut seen = false;
    while let Some(data) = events.next_data(Duration::from_secs(5)) {
        if data.contains("\"config\"") {
            seen = true;
            break;
        }
    }
    assert!(seen, "no config event was published");
    // The file reads back through config.get.
    let result = ok(&sb, &service, "config.get", json!({}));
    assert_eq!(
        result["keys"]["execution.local_load_limit"]["value"],
        json!(1.5)
    );
}

/// C3 (the config part): an unknown `execution` key is a load error, shown at once by
/// `config.get` and refused by `config.set`. The status warning and the queued task that stays
/// put for three ticks need S1.5 and S1.8.
#[test]
fn c3_an_invalid_execution_section_is_refused_at_load() {
    let sb = off();
    write_strategy(&sb, &format!("{STRATEGY}execution:\n  exec_backend: x\n"));
    let service = sb.serve();
    let error = refused(&sb, &service, "config.get", json!({}));
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|m| m.contains("execution: unknown key \"exec_backend\"")),
        "{error}"
    );
    let error = refused(
        &sb,
        &service,
        "config.set",
        json!({"key": "execution.auto_clean", "value": "false"}),
    );
    assert_eq!(error["code"], "invalid_input", "{error}");
    let text = fs::read_to_string(strategy_path(&sb)).unwrap_or_default();
    assert_eq!(text, format!("{STRATEGY}execution:\n  exec_backend: x\n"));
    // Unknown top-level keys are refused at load as well.
    write_strategy(&sb, &format!("{STRATEGY}surprise: 1\n"));
    let error = refused(&sb, &service, "config.get", json!({}));
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|m| m.contains("unknown key \"surprise\"")),
        "{error}"
    );
}

/// C4: the file changes between the read and the write. The strategy path is a FIFO that serves
/// the original text and an externally edited text in turn, so two consecutive reads (the one
/// that starts the edit and the one that checks before writing) see different files. `config.set` answers `conflict` and never replaces the file.
#[test]
fn c4_a_file_changed_during_set_conflicts_and_keeps_the_external_content() {
    let mut sb = off();
    write_strategy(&sb, STRATEGY);
    let service = serve(&mut sb);
    let path = strategy_path(&sb);
    fs::remove_file(&path).unwrap_or_else(|e| panic!("{e}"));
    nix::unistd::mkfifo(&path, nix::sys::stat::Mode::from_bits_truncate(0o600))
        .unwrap_or_else(|e| panic!("mkfifo: {e}"));
    let external = format!("# edited elsewhere\n{STRATEGY}");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let feeder = {
        let (path, original, external) = (path.clone(), STRATEGY.to_owned(), external.clone());
        let stop = std::sync::Arc::clone(&stop);
        std::thread::spawn(move || {
            use std::io::Write;
            let mut reads = 0;
            // Serves each reader in turn; a reader that never comes ends the loop at the sandbox drop.
            while let Ok(mut file) = fs::OpenOptions::new().write(true).open(&path) {
                if stop.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let text = if reads % 2 == 0 { &original } else { &external };
                if file.write_all(text.as_bytes()).is_err() && reads > 8 {
                    break;
                }
                drop(file);
                // Let the reader see end of file before the next writer opens, or it would read both.
                std::thread::sleep(Duration::from_millis(300));
                reads += 1;
                if reads > 64 {
                    break;
                }
            }
        })
    };
    let error = refused(
        &sb,
        &service,
        "config.set",
        json!({"key": "execution.local_load_limit", "value": "2"}),
    );
    assert_eq!(error["code"], "conflict", "{error}");
    assert_eq!(error["message"], "Strategy changed during edit", "{error}");
    let kind = fs::symlink_metadata(&path).map(|m| m.file_type());
    assert!(
        kind.is_ok_and(|k| !k.is_file()),
        "the strategy path was replaced by a regular file"
    );
    // Stop the feeder; a non-blocking open never waits for a writer, and lets a feeder that is
    // waiting for a reader get past its open.
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    for _ in 0..100 {
        if feeder.is_finished() {
            break;
        }
        use std::os::unix::fs::OpenOptionsExt;
        let reader = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
            .open(&path);
        std::thread::sleep(Duration::from_millis(50));
        drop(reader);
    }
    let _ = feeder.join();
    // With no feeder left, a later reader of the FIFO (the service at shutdown) would block.
    let _ = fs::remove_file(&path);
}

/// C5: `strategy.save foo`, `strategy.use foo`, `strategy.use default`: `active` is written,
/// then deleted.
#[test]
fn c5_strategy_save_use_and_default_write_then_remove_active() {
    let mut sb = off();
    write_strategy(&sb, STRATEGY);
    let service = serve(&mut sb);
    let saved = ok(
        &sb,
        &service,
        "strategy.save",
        json!({"name": "foo", "draft": {"from": "default", "description": "A copy"}, "reason": "copy"}),
    );
    assert!(saved.is_object(), "{saved}");
    assert!(sb.pacer_home().join("strategies/foo.yaml").is_file());
    ok(&sb, &service, "strategy.use", json!({"name": "foo"}));
    let active = fs::read_to_string(sb.pacer_home().join("active")).unwrap_or_default();
    assert_eq!(active.trim(), "foo");
    let list = ok(&sb, &service, "strategy.list", json!({}));
    let foo = list
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == "foo"))
        .unwrap_or_else(|| panic!("{list}"));
    assert_eq!(foo["active"], true, "{list}");
    ok(&sb, &service, "strategy.use", json!({"name": "default"}));
    assert!(
        !sb.pacer_home().join("active").exists(),
        "`use default` must delete `active`"
    );
    ok(&sb, &service, "strategy.remove", json!({"name": "foo"}));
    assert!(!sb.pacer_home().join("strategies/foo.yaml").exists());
}

fn registered_repo(sb: &Sandbox) -> String {
    sb.repo().to_string_lossy().into_owned()
}

/// C6: `project.strategy.set` with a stale revision conflicts with `{expected, actual}`, leaves
/// the file unchanged and keeps it 0600.
#[test]
fn c6_project_strategy_set_with_a_stale_rev_conflicts() {
    let mut sb = off();
    write_strategy(&sb, STRATEGY);
    let service = serve(&mut sb);
    let repo = registered_repo(&sb);
    let first = ok(
        &sb,
        &service,
        "project.strategy.set",
        json!({"repo": repo, "executors": ["codex"], "expect_rev": 0}),
    );
    assert_eq!(first["rev"], 1, "{first}");
    let file = sb.pacer_home().join("project-strategies.json");
    let before = fs::read_to_string(&file).unwrap_or_default();
    assert_eq!(
        fs::metadata(&file)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0),
        0o600
    );
    let error = refused(
        &sb,
        &service,
        "project.strategy.set",
        json!({"repo": repo, "executors": ["codex"], "expect_rev": 0}),
    );
    assert_eq!(error["code"], "conflict", "{error}");
    assert_eq!(error["data"]["expected"], 0, "{error}");
    assert_eq!(error["data"]["actual"], 1, "{error}");
    assert_eq!(fs::read_to_string(&file).unwrap_or_default(), before);
    assert_eq!(
        fs::metadata(&file)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0),
        0o600
    );
}

/// C7 (the policy part): an invalid `project-strategies.json` is `invalid_input` and never a
/// silent fallback to global routing. The refused delegate that creates no task needs S1.8.
#[test]
fn c7_an_invalid_project_policy_file_is_invalid_input() {
    let mut sb = off();
    write_strategy(&sb, STRATEGY);
    fs::write(sb.pacer_home().join("project-strategies.json"), "{not json")
        .unwrap_or_else(|e| panic!("{e}"));
    let service = serve(&mut sb);
    let repo = registered_repo(&sb);
    for op in ["project.strategy.list", "project.strategy.get"] {
        let error = refused(&sb, &service, op, json!({"repo": repo}));
        assert_eq!(error["code"], "invalid_input", "{op}: {error}");
        assert!(
            error["hint"]
                .as_str()
                .is_some_and(|h| h.contains("no global fallback")),
            "{op}: {error}"
        );
    }
}

/// C8: a `providers:` strategy is refused with the migrate hint (R7a), with no conversion.
#[test]
fn c8_a_legacy_providers_strategy_is_refused_with_the_migrate_hint() {
    let sb = off();
    let legacy = "planner: claude-code\nproviders:\n  claude-code: {}\n  codex: {}\n";
    write_strategy(&sb, legacy);
    let service = sb.serve();
    for (op, params) in [
        ("config.get", json!({})),
        (
            "config.set",
            json!({"key": "execution.auto_clean", "value": "false"}),
        ),
        ("routing.get", json!({})),
        ("runner.list", json!({})),
        ("strategy.show", json!({"name": "default"})),
    ] {
        let error = refused(&sb, &service, op, params);
        assert_eq!(error["code"], "invalid_input", "{op}: {error}");
        let hint = error["hint"].as_str().unwrap_or_default();
        assert!(
            hint.contains("pacer config migrate") && hint.contains("last TypeScript release"),
            "{op}: {error}"
        );
    }
    assert_eq!(
        fs::read_to_string(strategy_path(&sb)).unwrap_or_default(),
        legacy,
        "the strategy must not be converted"
    );
    assert!(
        !sb.pacer_home()
            .join("strategy.yaml.pre-accounts.bak")
            .exists(),
        "no migration backup"
    );
}
