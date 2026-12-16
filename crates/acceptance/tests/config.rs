//! S1.2 scenarios C1-C8: typed config and strategy, answered natively with the core off.
//! Every scenario runs with `PACER_CORE=off`; none may `allow_core_reach`.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

/// Starts the service. Status reads its usage through the built-in readers (S1.5), so there is
/// no core link to reach and nothing to allow.
fn serve(sb: &mut Sandbox) -> Service {
    sb.serve()
}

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

/// C4: replace the strategy after the edit opens its original snapshot, before its
/// conflict check. Stdio keeps background service readers out of the FIFO fixture.
#[test]
fn c4_a_file_changed_during_set_conflicts_and_keeps_the_external_content() {
    let sb = off();
    write_strategy(&sb, STRATEGY);
    // A FIFO has one byte stream shared by all readers. Service background loops
    // can split a YAML document with config.set, so use the real stdio door with
    // no service running. The two edit reads then see complete, distinct inputs.
    let mut rpc = sb.stdio();
    let hello = rpc.call("hello", json!({"protocol": 3}));
    assert!(hello["error"].is_null(), "{hello}");
    let path = strategy_path(&sb);
    fs::remove_file(&path).unwrap_or_else(|e| panic!("{e}"));
    nix::unistd::mkfifo(&path, nix::sys::stat::Mode::from_bits_truncate(0o600))
        .unwrap_or_else(|e| panic!("mkfifo: {e}"));
    let external = format!("# edited elsewhere\n{STRATEGY}");
    let replacement = path.with_extension("external");
    fs::write(&replacement, &external).unwrap_or_else(|e| panic!("{e}"));
    let feeder = {
        let path = path.clone();
        std::thread::spawn(move || {
            use std::{io::Write, os::unix::fs::OpenOptionsExt, time::Instant};
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut file = loop {
                match fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
                    .open(&path)
                {
                    Ok(file) => break file,
                    Err(error) if error.raw_os_error() == Some(nix::libc::ENXIO) => {
                        assert!(Instant::now() < deadline, "no strategy reader arrived");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("open strategy FIFO: {error}"),
                }
            };
            file.write_all(STRATEGY.as_bytes())
                .unwrap_or_else(|e| panic!("{e}"));
            // Keep the original descriptor open until the external edit is installed:
            // EOF releases the first read only after later reads see the replacement.
            fs::rename(replacement, path).unwrap_or_else(|e| panic!("{e}"));
        })
    };
    let reply = rpc.call(
        "config.set",
        json!({"key": "execution.local_load_limit", "value": "2"}),
    );
    feeder
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
    let error = &reply["error"]["data"];
    assert_eq!(error["code"], "conflict", "{reply}");
    assert_eq!(
        reply["error"]["message"], "Strategy changed during edit",
        "{reply}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("{e}")),
        external
    );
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

// ---- Both doors: every mutating S1.2 op, result and file together ----------------------

const TWO_RUNNERS: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [claude-code, codex]\n";

/// One door onto a core-off service: HTTP `/v3/ops` or `api --stdio`.
enum Door {
    Http(Service),
    Stdio(pacer_acceptance::Rpc),
}

impl Door {
    /// `Ok(result)` or `Err(error object)`.
    fn call(&mut self, sb: &Sandbox, op: &str, params: Value) -> Result<Value, Value> {
        match self {
            Door::Http(service) => {
                let reply = sb.http(service, op, params);
                let body = reply.json();
                if reply.status < 400 {
                    Ok(body["result"].clone())
                } else {
                    Err(body["error"].clone())
                }
            }
            Door::Stdio(rpc) => {
                let reply = rpc.call(op, params);
                if reply.get("error").is_some() {
                    // The stdio error object carries the code at `data.code`.
                    let error = &reply["error"];
                    Err(json!({
                        "code": error["data"]["code"],
                        "message": error["message"],
                        "data": error["data"],
                    }))
                } else {
                    Ok(reply["result"].clone())
                }
            }
        }
    }
}

fn door(sb: &mut Sandbox, name: &str) -> Door {
    open_door(sb, name, true)
}

/// A door for a strategy that does not load: the status timer has no usage readers to call, so
/// there is no skip to wait for.
fn door_without_strategy(sb: &mut Sandbox, name: &str) -> Door {
    open_door(sb, name, false)
}

fn open_door(sb: &mut Sandbox, name: &str, loadable: bool) -> Door {
    if name == "http" {
        Door::Http(if loadable { serve(sb) } else { sb.serve() })
    } else {
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol": 3}));
        Door::Stdio(rpc)
    }
}

/// The error object of a call that must have failed.
fn refusal(result: Result<Value, Value>, why: &str) -> Value {
    match result {
        Err(error) => error,
        Ok(value) => panic!("{why}, but it answered {value}"),
    }
}

fn file(sb: &Sandbox) -> String {
    fs::read_to_string(strategy_path(sb)).unwrap_or_default()
}

/// Calls a mutating op: it must answer ok and change the file (result and file together).
fn step(sb: &Sandbox, door: &mut Door, name: &str, op: &str, params: Value, changes: &str) {
    let before = file(sb);
    door.call(sb, op, params.clone())
        .unwrap_or_else(|e| panic!("[{name}] {op} {params} failed (was the file written?): {e}"));
    let after = file(sb);
    assert_ne!(before, after, "[{name}] {op} left the file unchanged");
    assert!(after.contains(changes), "[{name}] {op}: {after}");
}

fn revision_of(sb: &Sandbox, door: &mut Door, name: &str, op: &str, params: Value) -> Value {
    door.call(sb, op, params)
        .unwrap_or_else(|e| panic!("[{name}] {op}: {e}"))["revision"]
        .clone()
}

/// C9: no mutating op reports failure after committing its write, on either door.
#[test]
fn c9_every_mutating_s1_2_op_answers_ok_and_writes_on_both_doors() {
    for name in ["http", "stdio"] {
        let mut sb = off();
        write_strategy(&sb, TWO_RUNNERS);
        let mut door = door(&mut sb, name);
        let door = &mut door;
        step(
            &sb,
            door,
            name,
            "config.set",
            json!({"key": "execution.auto_clean", "value": "false"}),
            "auto_clean: false",
        );
        // The project policy lives beside the strategy, not in it.
        let repo = sb.repo();
        let set = door
            .call(
                &sb,
                "project.strategy.set",
                json!({"repo": repo, "executors": ["codex"], "expect_rev": 0}),
            )
            .unwrap_or_else(|e| panic!("[{name}] project.strategy.set: {e}"));
        assert!(set.is_object(), "[{name}] {set}");
        let removed = door
            .call(
                &sb,
                "project.strategy.remove",
                json!({"repo": repo, "expect_rev": 1}),
            )
            .unwrap_or_else(|e| panic!("[{name}] project.strategy.remove: {e}"));
        assert!(removed.is_object(), "[{name}] {removed}");
        step(
            &sb,
            door,
            name,
            "runner.set",
            json!({"id": "codex", "enabled": false}),
            "enabled: false",
        );
        step(
            &sb,
            door,
            name,
            "routing.set",
            json!({"rules": [{"kinds": ["tests"], "executors": ["codex"]}, {"executors": ["claude-code", "codex"]}]}),
            "tests",
        );
        let rev = revision_of(&sb, door, name, "runner.models.get", json!({"id": "codex"}));
        step(
            &sb,
            door,
            name,
            "runner.models.set",
            json!({"id": "codex", "expectedRevision": rev, "default": "gpt-5", "models": []}),
            "gpt-5",
        );
        let rev = revision_of(&sb, door, name, "runner.models.get", json!({"id": "codex"}));
        step(
            &sb,
            door,
            name,
            "runner.models.set_many",
            json!({"expectedRevision": rev, "runners": [{"id": "codex", "default": "gpt-6", "models": []}]}),
            "gpt-6",
        );
        let got = door
            .call(&sb, "dispatch.tierTargets.get", json!({}))
            .unwrap_or_else(|e| panic!("[{name}] {e}"));
        step(
            &sb,
            door,
            name,
            "dispatch.tierTargets.set",
            json!({"expectedRevision": got["revision"], "targets": got["targets"]}),
            "dispatch",
        );
        step(
            &sb,
            door,
            name,
            "runner.remove",
            json!({"id": "codex"}),
            "claude-code",
        );
    }
}

const OPENCODE: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\n  oc: {kind: endpoint, source: opencode, provider: acme, usage: metered}\nrunners:\n  claude-code: {}\n  codex: {}\n  \"opencode#oc\": {model: acme/one}\nrouting:\n  - default: [claude-code, codex]\n";

/// C10: `runner.list` and `strategy.preview` read usage through the built-in readers (S1.5), so
/// core-off they answer natively at once on both doors: no `unavailable`, no wait, no write.
#[test]
fn c10_preview_and_runner_list_answer_natively_on_both_doors() {
    for name in ["http", "stdio"] {
        let mut sb = off();
        write_strategy(&sb, TWO_RUNNERS);
        let before = file(&sb);
        let mut door = door(&mut sb, name);
        let started = std::time::Instant::now();
        let runners = door
            .call(&sb, "runner.list", json!({}))
            .unwrap_or_else(|e| panic!("[{name}] runner.list: {e}"));
        assert!(runners.is_array(), "[{name}] {runners}");
        assert!(
            !runners.as_array().unwrap_or(&vec![]).is_empty(),
            "[{name}] {runners}"
        );
        // A malformed draft is a plain invalid_input, not `unavailable`.
        let error = refusal(
            door.call(&sb, "strategy.preview", json!({})),
            "an empty draft must be refused",
        );
        assert_eq!(error["code"], "invalid_input", "[{name}] {error}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "[{name}] took {:?}",
            started.elapsed()
        );
        assert_eq!(file(&sb), before, "[{name}] nothing may be written");
    }
}

/// C11: the model check of an OpenCode-sourced runner needs discovery from the core process
/// (S2). Core-off the listing is unknown, so the save goes through with a warning that the model
/// could not be checked, on both doors.
#[test]
fn c11_opencode_model_checks_save_with_a_could_not_be_checked_warning() {
    for name in ["http", "stdio"] {
        let mut sb = off();
        write_strategy(&sb, OPENCODE);
        let mut door = door(&mut sb, name);
        let door = &mut door;
        let rev = revision_of(
            &sb,
            door,
            name,
            "runner.models.get",
            json!({"id": "opencode#oc"}),
        );
        let before = file(&sb);
        let set = door
            .call(
                &sb,
                "runner.models.set",
                json!({"id": "opencode#oc", "expectedRevision": rev, "default": "acme/two", "models": []}),
            )
            .unwrap_or_else(|e| panic!("[{name}] runner.models.set: {e}"));
        assert!(
            set["warnings"][0]
                .as_str()
                .is_some_and(|w| w.contains("could not be checked")),
            "[{name}] {set}"
        );
        assert_ne!(file(&sb), before, "[{name}] the save must be written");
        assert!(file(&sb).contains("acme/two"), "[{name}]");
        let set = door
            .call(
                &sb,
                "runner.set",
                json!({"id": "opencode#oc", "model": "acme/three"}),
            )
            .unwrap_or_else(|e| panic!("[{name}] runner.set: {e}"));
        assert!(file(&sb).contains("acme/three"), "[{name}] {set}");
        // N20: TypeScript's `runnersConfig.set` (src/core/runners-config.ts:143-145) warns
        // "<model> could not be checked: <note>" when the listing is unknown.
        assert!(
            set["warnings"]
                .as_array()
                .is_some_and(|w| w.iter().any(|w| w
                    .as_str()
                    .is_some_and(|w| w.contains("acme/three could not be checked")))),
            "[{name}] runner.set must warn that the model could not be checked: {set}"
        );
    }
}

/// C12: the legacy refusal fires at every strategy entry point, on both doors, and converts
/// nothing.
#[test]
fn c12_the_legacy_refusal_fires_at_every_entry_point_on_both_doors() {
    let legacy = "planner: claude-code\nproviders:\n  claude-code: {}\n  codex: {}\n";
    for name in ["http", "stdio"] {
        let mut sb = off();
        write_strategy(&sb, legacy);
        let mut door = door_without_strategy(&mut sb, name);
        let repo = sb.repo();
        for (op, params) in [
            ("config.get", json!({})),
            (
                "config.set",
                json!({"key": "execution.auto_clean", "value": "false"}),
            ),
            (
                "strategy.preview",
                json!({"draft": {"from": "default", "set": {"pacing.order": ["codex"]}}}),
            ),
            (
                "strategy.save",
                json!({"name": "foo", "draft": {"from": "default", "description": "A copy"}, "reason": "copy"}),
            ),
            ("runner.list", json!({})),
            ("routing.get", json!({})),
            ("strategy.show", json!({"name": "default"})),
            (
                "project.strategy.set",
                json!({"repo": repo, "executors": ["codex"], "expect_rev": 0}),
            ),
            ("project.strategy.get", json!({"repo": repo})),
        ] {
            let error = refusal(
                door.call(&sb, op, params),
                "a legacy strategy must be refused",
            );
            assert_eq!(error["code"], "invalid_input", "[{name}] {op}: {error}");
            let text = error.to_string();
            assert!(
                text.contains("pacer config migrate") && text.contains("last TypeScript release"),
                "[{name}] {op}: {error}"
            );
        }
        assert_eq!(
            file(&sb),
            legacy,
            "[{name}] the strategy must not be converted"
        );
    }
}

/// C13: an `active` name that is not a strategy name never escapes `PACER_HOME`.
#[test]
fn c13_an_active_name_outside_the_strategies_directory_is_invalid_input() {
    let sb = off();
    write_strategy(&sb, TWO_RUNNERS);
    let outside = sb.pacer_home().join("..").join("outside-strategy");
    fs::create_dir_all(&outside).unwrap_or_else(|e| panic!("{e}"));
    fs::write(outside.join("evil.yaml"), TWO_RUNNERS).unwrap_or_else(|e| panic!("{e}"));
    let evil = outside.join("evil");
    for name in [
        evil.to_string_lossy().into_owned(),
        "../outside-strategy/evil".into(),
        "a/b".into(),
    ] {
        fs::write(sb.pacer_home().join("active"), format!("{name}\n"))
            .unwrap_or_else(|e| panic!("{e}"));
        let mut rpc = sb.stdio();
        rpc.call("hello", json!({"protocol": 3}));
        for (op, params) in [
            ("config.get", json!({})),
            (
                "config.set",
                json!({"key": "execution.auto_clean", "value": "false"}),
            ),
        ] {
            let reply = rpc.call(op, params);
            assert_eq!(
                reply["error"]["data"]["code"], "invalid_input",
                "{name} {op}: {reply}"
            );
        }
        assert_eq!(
            fs::read_to_string(outside.join("evil.yaml")).unwrap_or_default(),
            TWO_RUNNERS,
            "{name}: the outside file must not be rewritten"
        );
        let mode = fs::metadata(&outside)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0);
        assert_ne!(
            mode, 0o700,
            "{name}: the outside directory must not be chmodded"
        );
    }
}
