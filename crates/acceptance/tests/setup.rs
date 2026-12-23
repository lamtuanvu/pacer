//! S4.8, native setup with isolated homes and inert tools on PATH.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};

fn world(strategy: Option<&str>) -> Sandbox {
    let mut sb = Sandbox::new(Opts {
        strategy_yaml: strategy.map(str::to_owned),
        ..Opts::core_off()
    });
    sb.set_env("PACER_LOGIN_ENV", "off");
    for bin in ["launchctl", "systemctl", "gh"] {
        sb.stub_script(bin, "#!/bin/sh\nexit 127\n");
    }
    sb
}
fn result(value: Value) -> Value {
    assert!(value.get("error").is_none(), "{value}");
    value["result"].clone()
}
fn item<'a>(list: &'a Value, id: &str) -> &'a Value {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap()
}
#[test]
fn fresh_checklist_and_native_init() {
    let sb = world(None);
    sb.stub_script("codex", "#!/bin/sh\nexit 0\n");
    std::fs::create_dir_all(sb.home().join(".codex")).unwrap();
    std::fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let first = result(rpc.call("setup.check", json!({})));
    for id in ["executor", "planner", "first"] {
        assert_eq!(item(&first, id)["status"], "pending", "{first}");
    }
    assert_eq!(first["policy"], json!({"mode": "open", "plugins": 0}));
    result(rpc.call("setup.init", json!({"planner": "codex"})));
    let after = result(rpc.call("setup.check", json!({})));
    assert_eq!(item(&after, "planner")["status"], "done", "{after}");
    assert_eq!(after["integration"]["invocation"], "unverified");
}

#[test]
fn health_update_stores_fingerprint_and_clears_required_at_a_bound() {
    use std::os::unix::fs::PermissionsExt;
    let mut sb = world(None);
    sb.set_env("PACER_TEST_DOCTOR_HANG_MS", "50");
    std::fs::write(sb.pacer_home().join("setup-health.required"), "1\n").unwrap();
    let service = sb.serve();
    let started = std::time::Instant::now();
    let reply = sb.http(&service, "setup.health", json!({"trigger": "update"}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    let report = result(reply.json());
    assert_eq!(report["trigger"], "update");
    assert_eq!(report["skipFullWindow"], false);
    assert_eq!(report["steps"].as_array().unwrap().len(), 6);
    let file = sb.pacer_home().join("setup-health.json");
    let stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(stored["fingerprint"]["integrationHashes"], json!({}));
    assert_eq!(
        stored["fingerprint"]["appVersion"],
        report["fingerprint"]["appVersion"]
    );
    assert!(!sb.pacer_home().join("setup-health.required").exists());
    assert_eq!(
        std::fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // A changed binary version in a previous record must never permit a skip.
    let mut changed = stored;
    changed["fingerprint"]["appVersion"] = json!("0.0.0-old");
    std::fs::write(
        sb.pacer_home().join("setup-health.json"),
        changed.to_string(),
    )
    .unwrap();
    let again = result(sb.http(&service, "setup.health", json!({})).json());
    assert_eq!(again["skipFullWindow"], false);
    let invalid = sb.http(&service, "setup.health", json!({"trigger": "other"}));
    assert_ne!(invalid.status, 200);
}

#[test]
fn notification_skip_preserves_settings_and_executor_is_refused() {
    let sb = world(None);
    std::fs::write(
        sb.pacer_home().join("settings.json"),
        r#"{"theme":"dark","setup":{"custom":true}}"#,
    )
    .unwrap();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    assert_eq!(
        result(rpc.call("setup.skip", json!({}))),
        json!({"skipped": true})
    );
    let settings: Value =
        serde_json::from_slice(&std::fs::read(sb.pacer_home().join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(
        settings,
        json!({"theme":"dark","setup":{"custom":true,"notifications_skipped":true}})
    );
    drop(rpc);
    let mut sb = sb;
    sb.set_env("PACER_ROLE", "executor");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    assert_eq!(
        rpc.call("setup.skip", json!({}))["error"]["data"]["code"],
        "not_allowed"
    );
}

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex, usage: reactive}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

#[test]
fn onboarding_creates_a_committed_readme_and_queues_through_admission() {
    let sb = world(Some(STRATEGY));
    sb.stub_script("codex", "#!/bin/sh\nexit 0\n");
    std::fs::create_dir_all(sb.home().join(".codex")).unwrap();
    std::fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let tried = result(rpc.call("onboarding.try", json!({})));
    assert_eq!(tried["executor"], "codex", "{tried}");
    let repo = std::path::Path::new(tried["repo"].as_str().unwrap());
    assert!(repo.starts_with(sb.pacer_home().join("onboarding")));
    let git = sb.run_on_path(
        "git",
        &["-C", repo.to_str().unwrap(), "show", "HEAD:README.md"],
    );
    assert_eq!(git.code, 0, "{git:?}");
    assert!(git.stdout.contains("# Your first pacer delegation"));
    let task = result(rpc.call("task.get", json!({"id": tried["task_id"]})));
    assert_eq!(task["state"], "queued", "{task}");
    // Check the canonical durable row rather than a client projection.
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let row = store
        .read(tried["task_id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(row["source"], "onboarding");
    assert_eq!(row["kind"], "docs");
    assert_eq!(row["brief"]["acceptance"], "test -s SUMMARY.md");
    assert_eq!(row["timeoutS"].as_f64(), Some(900.0));
    assert_eq!(row["placement"]["requested"], "current");
}

#[test]
fn onboarding_without_executor_and_in_executor_session_are_refused() {
    let mut sb = world(Some(
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrouting: []\n",
    ));
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("onboarding.try", json!({}));
    assert_eq!(
        reply["error"]["message"], "Add an executor first",
        "{reply}"
    );
    assert!(!sb.pacer_home().join("onboarding").exists());
    drop(rpc);
    sb.set_env("PACER_ROLE", "executor");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    assert_eq!(
        rpc.call("onboarding.try", json!({}))["error"]["data"]["code"],
        "not_allowed"
    );
}

#[test]
fn concurrent_onboarding_has_one_already_starting_conflict() {
    use std::sync::{Arc, Barrier};
    let sb = world(Some(STRATEGY));
    sb.stub_script("codex", "#!/bin/sh\nexit 0\n");
    std::fs::create_dir_all(sb.home().join(".codex")).unwrap();
    std::fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    // Hold the first initialization long enough for the second request to meet its lock.
    sb.stub_script(
        "git",
        "#!/bin/sh\nif [ \"$7\" = init ]; then sleep 1; fi\nexec /usr/bin/git \"$@\"\n",
    );
    let mut first = sb.stdio();
    let mut second = sb.stdio();
    first.call("hello", json!({"protocol": 3}));
    second.call("hello", json!({"protocol": 3}));
    let barrier = Arc::new(Barrier::new(2));
    let b = barrier.clone();
    let thread = std::thread::spawn(move || {
        b.wait();
        first.call("onboarding.try", json!({}))
    });
    barrier.wait();
    let second = second.call("onboarding.try", json!({}));
    let first = thread.join().unwrap();
    let (ok, conflict) = if first.get("error").is_some() {
        (second, first)
    } else {
        (first, second)
    };
    assert!(ok.get("error").is_none(), "{ok}");
    assert_eq!(conflict["error"]["data"]["code"], "conflict", "{conflict}");
    assert_eq!(
        conflict["error"]["message"],
        "A first delegation is already starting"
    );
}

#[test]
fn onboarding_skip_updates_the_checklist_and_publishes_setup_change() {
    let sb = world(None);
    let service = sb.serve();
    let mut events = sb.events(&service, None);
    let skip = sb.http(&service, "onboarding.skip", json!({}));
    assert_eq!(skip.status, 200, "{}", skip.body);
    let checklist = result(sb.http(&service, "setup.check", json!({})).json());
    assert_eq!(item(&checklist, "first")["status"], "done");
    assert_eq!(item(&checklist, "first")["detail"], "Skipped");
    let mut seen = false;
    while let Some(data) = events.next_data(std::time::Duration::from_secs(5)) {
        if data.contains("\"area\":\"setup\"") {
            seen = true;
            break;
        }
    }
    assert!(seen, "setup mutation emitted no setup change event");
}

#[test]
fn setup_and_init_cli_keep_existing_strategy_and_validate_flags() {
    let sb = world(None);
    let init = sb.cli(&["init", "--planner", "codex", "--json", "--no-dashboard"]);
    assert_eq!(init.code, 0, "{init:?}");
    let body: Value = serde_json::from_str(&init.stdout).unwrap();
    assert_eq!(body["planner"], "codex");
    assert_eq!(body["applied"], true);
    assert_eq!(body["service"], false);
    let path = sb.pacer_home().join("strategy.yaml");
    let before = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{before}\n# user's customization\n")).unwrap();
    let setup = sb.cli(&["setup", "--planner", "codex", "--json", "--no-dashboard"]);
    assert_eq!(setup.code, 0, "{setup:?}");
    assert!(
        std::fs::read_to_string(path)
            .unwrap()
            .contains("# user's customization")
    );
    assert_eq!(sb.cli(&["setup", "--bogus"]).code, 2);
    assert_eq!(sb.cli(&["init", "--planner", "grok"]).code, 2);
    assert_eq!(sb.cli(&["init", "--agents", "codex"]).code, 2);
    std::fs::write(sb.pacer_home().join("strategy.yaml"), "planner: [invalid").unwrap();
    assert_eq!(sb.cli(&["setup", "--json"]).code, 1);
    let mut sb = sb;
    sb.set_env("PACER_ROLE", "executor");
    assert_ne!(sb.cli(&["setup", "--json"]).code, 0);
}

#[cfg(feature = "test-seams")]
#[test]
fn unchanged_clean_health_fingerprint_can_skip_full_window() {
    use std::os::unix::fs::PermissionsExt;
    let mut sb = world(Some(
        "planner: codex\naccounts:\n  codex: {kind: codex}\n  claude: {kind: claude, usage: reactive}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n",
    ));
    sb.stub_script("pacer", "#!/bin/sh\nexit 0\n");
    sb.set_env("PACER_BIN", sb.stubs_dir().join("pacer").to_str().unwrap());
    sb.stub_script("codex", "#!/bin/sh\nexit 0\n");
    sb.stub_script("claude", "#!/bin/sh\nexit 0\n");
    for folder in [".codex", ".claude"] {
        std::fs::create_dir_all(sb.home().join(folder)).unwrap();
    }
    std::fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    std::fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    std::fs::write(
        sb.pacer_home().join("settings.json"),
        r#"{"setup":{"notifications_skipped":true}}"#,
    )
    .unwrap();
    let root = sb.scratch("fake-service");
    let stable = sb.scratch("stable").join("pacer");
    std::fs::write(&stable, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&stable, std::fs::Permissions::from_mode(0o755)).unwrap();
    sb.set_env("PACER_BIN", stable.to_str().unwrap());
    sb.set_env("PACER_TEST_SERVICE_ROOT", root.to_str().unwrap());
    sb.set_env(
        "PACER_TEST_SERVICE_LABEL",
        &format!("com.pacer.test.s48{}", std::process::id()),
    );
    sb.set_env("PACER_TEST_DESKTOP_IDENTIFIER", "dev.pacer.desktop.fixture");
    sb.set_env("PACER_TEST_SERVICE_WAIT_MS", "800");
    let service = sb.serve();
    std::fs::write(root.join("pid"), service.pid.to_string()).unwrap();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let installed = sb.cli(&["service", "install"]);
    assert_eq!(installed.code, 0, "{installed:?}");
    let first = result(
        sb.http(&service, "setup.health", json!({"trigger":"update"}))
            .json(),
    );
    assert_eq!(first["attentionCount"], 0, "{first}");
    assert_eq!(first["skipFullWindow"], false);
    let next = result(sb.http(&service, "setup.health", json!({})).json());
    assert_eq!(next["skipFullWindow"], true, "{next}");
    std::fs::write(sb.pacer_home().join("setup-health.required"), "1\n").unwrap();
    let forced = result(sb.http(&service, "setup.health", json!({})).json());
    assert_eq!(forced["trigger"], "update");
    assert_eq!(forced["skipFullWindow"], false);
}

fn multi_account_world() -> Sandbox {
    let mut sb = world(Some(
        "planner: codex\naccounts:\n  secondary: {kind: codex, home: ~/secondary}\n  missing: {kind: codex, orca_account: unavailable}\n  primary: {kind: codex}\n  claude: {kind: claude}\nrouting: []\n",
    ));
    sb.stub_script("pacer", "#!/bin/sh\nexit 0\n");
    sb.set_env("PACER_BIN", sb.stubs_dir().join("pacer").to_str().unwrap());
    sb.stub_script("codex", "#!/bin/sh\nexit 0\n");
    sb.stub_script("claude", "#!/bin/sh\nexit 0\n");
    sb
}

#[test]
fn blank_tty_prompts_keep_the_configured_default_account() {
    let sb = multi_account_world();
    let before = std::fs::read(sb.pacer_home().join("strategy.yaml")).unwrap();
    let reply = sb.cli_tty(&["setup", "--no-dashboard"], "\n\nn\nn\nn\nn\n");
    assert_eq!(reply.code, 0, "{reply:?}");
    assert!(
        reply.stdout.contains("Choose planner account for codex"),
        "{reply:?}"
    );
    assert!(reply.stdout.contains("Account [2]"), "{reply:?}");
    assert!(
        !reply.stdout.contains("unavailable") && !reply.stdout.contains("missing"),
        "{reply:?}"
    );
    assert_eq!(
        std::fs::read(sb.pacer_home().join("strategy.yaml")).unwrap(),
        before
    );
}

#[test]
fn invalid_tty_planner_and_account_choices_are_usage_errors() {
    for (answers, error) in [
        ("99\n", "invalid planner choice"),
        ("\n99\n", "invalid planner account choice"),
        ("+1\n", "invalid planner choice"),
        ("\n+1\n", "invalid planner account choice"),
    ] {
        let sb = multi_account_world();
        let before = std::fs::read(sb.pacer_home().join("strategy.yaml")).unwrap();
        let reply = sb.cli_tty(&["init"], answers);
        assert_eq!(reply.code, 2, "{reply:?}");
        assert!(reply.stderr.contains(error), "{reply:?}");
        assert_eq!(
            std::fs::read(sb.pacer_home().join("strategy.yaml")).unwrap(),
            before
        );
    }
}

#[test]
fn explicit_default_account_reuses_the_default_manifest_record() {
    let mut sb = world(Some(
        "planner: codex\naccounts:\n  primary: {kind: codex}\nrouting: []\n",
    ));
    sb.stub_script("codex", "#!/bin/sh\nexit 0\n");
    sb.stub_script("pacer", "#!/bin/sh\nexit 0\n");
    sb.set_env("PACER_BIN", sb.stubs_dir().join("pacer").to_str().unwrap());
    let manifest = sb.pacer_home().join("install-manifest.json");
    std::fs::write(&manifest, json!({"version":1,"planners":{"codex":{"planner":"codex","installedAt":1,"pacerArgv":["pacer"],"account":"primary","files":[]}}}).to_string()).unwrap();
    let before = std::fs::read(&manifest).unwrap();
    for consent in [false, true] {
        let mut args = vec!["init", "--planner", "codex#primary", "--json"];
        // Explicit agents is consent in a non-TTY, without installing a service.
        if consent {
            args.extend(["--agents", "codex"]);
        }
        let reply = sb.cli(&args);
        assert_eq!(reply.code, 0, "{reply:?}");
        let value: Value = serde_json::from_str(&reply.stdout).unwrap();
        assert_eq!(value["agents"][0]["status"], "already connected", "{value}");
        assert_eq!(value["agents"][0]["installed"], true);
        assert_eq!(value["planner"], "codex");
        assert_eq!(
            std::fs::read(&manifest).unwrap(),
            before,
            "reinstalled an existing integration"
        );
    }
}

#[test]
fn setup_json_counts_only_eligible_policy_plugins() {
    let strategy = "planner: codex\naccounts:\n  primary: {kind: codex}\nrouting: []\nplugins:\n  policy: {mode: closed}\n  disabled: [disabled]\n  installed:\n    eligible: {version: 1.0.0, capabilities: [], policy: true}\n    disabled: {version: 1.0.0, capabilities: [], policy: true}\n    refused: {version: 1.0.0, capabilities: [], policy: true}\n    pacer-usage: {version: 1.0.0, capabilities: [], policy: true}\n";
    let sb = world(Some(strategy));
    for id in [
        "eligible",
        "disabled",
        "ungranted",
        "refused",
        "pacer-usage",
    ] {
        let folder = sb.pacer_home().join("plugins").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        let manifest = json!({"id":id,"version":"1.0.0","publisher":"fixture","host":">=1.10.0","entry": if id == "refused" {"../escape"} else {"unused.js"},"contributes":{"policy":{}},"capabilities":[]});
        std::fs::write(folder.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    }
    let reply = sb.cli(&["setup", "--json"]);
    assert_eq!(reply.code, 0, "{reply:?}");
    let value: Value = serde_json::from_str(&reply.stdout).unwrap();
    assert_eq!(value["policy"], json!({"mode":"closed","plugins":1}));
}

/// `pacer-planners` off: setup previews the agents first, as TypeScript, so it refuses before it
/// rewrites the planner, asks for the login service or touches an agent folder.
#[test]
fn setup_with_the_planner_plugin_off_changes_nothing() {
    let strategy = "planner: codex\naccounts:\n  codex: {kind: codex}\n  claude: {kind: claude}\nrouting: []\n";
    let off = format!("{strategy}plugins:\n  disabled: [pacer-planners]\n");
    let args = [
        "setup",
        "--planner",
        "claude-code",
        "--agents",
        "claude-code",
        "--json",
        "--no-dashboard",
    ];
    let run = |text: &str, extra: &[&str]| {
        let mut sb = world(Some(text));
        let calls = sb.scratch("service-manager").join("calls");
        for bin in ["launchctl", "systemctl", "loginctl"] {
            sb.stub_script(
                bin,
                &format!(
                    "#!/bin/sh\necho \"{bin} $*\" >> '{}'\nexit 1\n",
                    calls.display()
                ),
            );
        }
        sb.stub_script("claude", "#!/bin/sh\nexit 0\n");
        sb.stub_script("pacer", "#!/bin/sh\nexit 0\n");
        sb.set_env("PACER_BIN", sb.stubs_dir().join("pacer").to_str().unwrap());
        let out = sb.cli(&[&args[..], extra].concat());
        let after = std::fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap();
        (
            sb,
            out,
            after,
            std::fs::read_to_string(calls).unwrap_or_default(),
        )
    };
    // The same request with the plugin on does the work.
    let (sb, out, after, _) = run(strategy, &[]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(after.contains("planner: claude"), "{after}");
    assert!(sb.home().join(".claude").exists());
    for extra in [&[][..], &["--service"], &["--yes"]] {
        let (sb, out, after, calls) = run(&off, extra);
        assert_eq!(out.code, 1, "{extra:?}: {out:?}");
        assert!(
            out.stderr
                .contains("planner plugin unavailable: claude-code"),
            "{extra:?}: {out:?}"
        );
        assert_eq!(after, off, "{extra:?}");
        for made in [".claude", ".config/systemd", "Library/LaunchAgents"] {
            assert!(!sb.home().join(made).exists(), "{extra:?}: {made}");
        }
        assert_eq!(calls, "", "{extra:?}: the service manager was asked");
    }
}

/// A manifest that is JSON but holds a record that cannot be read, here of an agent this setup
/// connects nothing of: refused before the planner, the login service or an agent folder changes.
#[test]
fn setup_with_a_malformed_manifest_record_changes_nothing() {
    let strategy = "planner: codex\naccounts:\n  codex: {kind: codex}\n  claude: {kind: claude}\nrouting: []\n";
    let manifest = r#"{"version":1,"planners":{"codex":{"x":1}}}"#;
    for extra in [&[][..], &["--service"], &["--yes"]] {
        let mut sb = world(Some(strategy));
        let calls = sb.scratch("service-manager").join("calls");
        for bin in ["launchctl", "systemctl", "loginctl"] {
            sb.stub_script(
                bin,
                &format!(
                    "#!/bin/sh\necho \"{bin} $*\" >> '{}'\nexit 1\n",
                    calls.display()
                ),
            );
        }
        for bin in ["claude", "pacer"] {
            sb.stub_script(bin, "#!/bin/sh\nexit 0\n");
        }
        sb.set_env("PACER_BIN", sb.stubs_dir().join("pacer").to_str().unwrap());
        let path = sb.pacer_home().join("install-manifest.json");
        std::fs::write(&path, manifest).unwrap();
        let args = [
            "setup",
            "--planner",
            "claude-code",
            "--agents",
            "claude-code",
            "--json",
            "--no-dashboard",
        ];
        let out = sb.cli(&[&args[..], extra].concat());
        assert_eq!(out.code, 1, "{extra:?}: {out:?}");
        assert!(out.stderr.contains("codex"), "{extra:?}: {out:?}");
        let after = std::fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap();
        assert_eq!(after, strategy, "{extra:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), manifest);
        for made in [".claude", ".config/systemd", "Library/LaunchAgents"] {
            assert!(!sb.home().join(made).exists(), "{extra:?}: {made}");
        }
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap_or_default(),
            "",
            "{extra:?}: the service manager was asked"
        );
    }
}
