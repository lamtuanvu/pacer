//! C3 CLI scenarios. No real account, agent, host, Keychain or service manager is used.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::Value;
const BASE: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\n  codex: {kind: codex, usage: quota}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [codex]\n";
fn sandbox() -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(BASE.into());
    let mut sb = Sandbox::new(opts);
    sb.set_env("PACER_LOGIN_ENV", "off");
    for agent in [
        "claude",
        "codex",
        "opencode",
        "cursor-agent",
        "security",
        "ssh",
        "launchctl",
        "systemctl",
    ] {
        sb.stub_script(
            agent,
            "#!/bin/sh\nprintf 'unexpected external command\\n' >&2\nexit 97\n",
        );
    }
    sb
}
#[test]
fn account_add_list_and_signin_keep_the_login_in_the_sandbox() {
    let mut sb = sandbox();
    sb.stub_script(
        "claude",
        "#!/bin/sh\n[ \"$CLAUDE_CONFIG_DIR\" = \"$HOME/.claude-work\" ] || exit 91\nexit 0\n",
    );
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli(&["account", "add", "claude", "work"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("Added account work."));
    let out = sb.cli(&["account", "list", "--json"]);
    assert_eq!(out.code, 0, "{out:?}");
    let rows: Value = serde_json::from_str(&out.stdout).unwrap();
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "work")
        .unwrap();
    assert!(row.get("signin_command").is_none());
    assert_eq!(row["kind"], "claude");
    let out = sb.cli(&["account", "signin", "work"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains(".claude-work"));
    assert!(!sb.marker_present());
}
#[test]
fn runner_unknown_is_two_with_hint_and_list_is_config_not_runtime() {
    let mut sb = sandbox();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli(&["runner", "rm", "codex#missing"]);
    assert_eq!(out.code, 2, "{out:?}");
    assert!(
        out.stderr
            .contains("Check the runner id, account and host configuration."),
        "{out:?}"
    );
    let out = sb.cli(&["runner", "list", "--json"]);
    assert_eq!(out.code, 0, "{out:?}");
    let rows: Value = serde_json::from_str(&out.stdout).unwrap();
    assert!(rows.as_array().unwrap().iter().any(|r| r["id"] == "codex"));
}
#[test]
fn executor_settings_blocks_and_unblocks() {
    let mut sb = sandbox();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli(&[
        "executor",
        "set",
        "codex",
        "--enabled",
        "false",
        "--max-tasks",
        "2",
    ]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.starts_with("codex: updated\n"), "{out:?}");
    let out = sb.cli(&[
        "executor", "block", "codex", "--for", "1h", "--reason", "fixture",
    ]);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.stdout, "codex: Blocked by you\n");
    let out = sb.cli(&["executor", "list"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("codex: blocked by user until"),
        "{out:?}"
    );
    let out = sb.cli(&["executor", "unblock", "codex"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.starts_with("codex: unblocked\n"), "{out:?}");
}
#[test]
fn plugin_owner_down_is_named_with_exit_one() {
    let mut sb = sandbox();
    sb.set_env("PACER_API", "inprocess");
    let out = sb.cli(&["plugin", "list"]);
    assert_eq!(out.code, 1, "{out:?}");
    assert!(out.stderr.contains("owner"), "{out:?}");
}
#[test]
fn accepted_cutover_retirements_are_explicit() {
    let sb = sandbox();
    for args in [
        &["bench"][..],
        &["orca", "status"][..],
        &["plugin", "install"][..],
    ] {
        let out = sb.cli(args);
        assert_eq!(out.code, 2, "{out:?}");
        assert!(out.stderr.contains("retired"), "{out:?}");
    }
}

#[test]
fn x_strips_plugin_controls_preserves_flags_and_exit_code() {
    use serde_json::json;
    use std::{fs, os::unix::fs::PermissionsExt};
    let mut sb = sandbox();
    let root = sb.pacer_home().join("plugins");
    let dir = root.join("fx-cli");
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({"id":"fx-cli","version":"1.0.0","publisher":"fixture","host":">=1.13.0","tier":"free","reentrant":false,"entry":"run.sh","capabilities":[],"contributes":{"commands":[{"name":"echo","summary":"Echo."}]}});
    fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    fs::write(dir.join("result.json"),json!({"stdout":"\u{1b}[31mred\u{1b}[0m\u{1b}]title\u{7}\n","stderr":"\u{9b}2Jproblem\u{202e}\n","exitCode":7}).to_string()).unwrap();
    fs::write(dir.join("run.sh"),r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
 id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
 case "$line" in
  *'"method":"plugin.hello"'*) reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[],\"features\":[]}";;
  *'"method":"command.run"'*) printf '%s\n' "$line" > last.json; reply "$id" "$(cat result.json)";;
  *) reply "$id" '{}';;
 esac
done
"#).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        sb.pacer_home().join("plugin-tools.json"),
        json!({"planner":["fx-cli"]}).to_string(),
    )
    .unwrap();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let enable = sb.cli(&["plugin", "enable", "fx-cli", "--yes"]);
    assert_eq!(enable.code, 0, "{enable:?}");
    // Granting a plugin clears old planner consent; this is the fixture person opting in.
    fs::write(
        sb.pacer_home().join("plugin-tools.json"),
        json!({"planner":["fx-cli"]}).to_string(),
    )
    .unwrap();
    let out = sb.cli(&["x", "fx-cli", "echo", "--help", "--json", "--", "two words"]);
    assert_eq!(out.code, 7, "{out:?}");
    assert_eq!(out.stdout, "red\n");
    assert_eq!(out.stderr, "problem\n");
    let last: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("last.json")).unwrap()).unwrap();
    assert_eq!(
        last["params"]["argv"],
        json!(["--help", "--json", "--", "two words"])
    );
    assert!(!sb.marker_present());
}

#[test]
fn terminal_account_and_runner_wizards_retry_invalid_fields() {
    let mut sb = sandbox();
    sb.stub_script(
        "codex",
        "#!/bin/sh\n[ \"$1\" = login ] || exit 91\nexit 0\n",
    );
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli_pty(
        &["account", "add"],
        &[
            ("What do you want to add?", "wrong"),
            ("What do you want to add?", "2"),
            ("Name (lowercase", "Bad"),
            ("Name (lowercase", "codex"),
            ("Name (lowercase", "work"),
        ],
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("Choose 1, 2 or 3."), "{out:?}");
    assert!(
        out.stdout.contains("Account codex already exists"),
        "{out:?}"
    );
    assert!(out.stdout.contains("Added account work."), "{out:?}");
    let out = sb.cli_pty(
        &["runner", "add"],
        &[("Runner (agent#account)", "codex#work")],
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("Added runner codex#work."), "{out:?}");
    let out = sb.cli(&["account", "list", "--json"]);
    assert!(out.stdout.contains("codex#work"), "{out:?}");
}

#[test]
fn terminal_delete_home_names_the_folder_and_cancellation_preserves_account() {
    let mut sb = sandbox();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    assert_eq!(
        sb.cli(&["account", "add", "codex", "work", "--no-login"])
            .code,
        0
    );
    let out = sb.cli_pty(
        &["account", "rm", "work", "--delete-home"],
        &[("[y/N] ", "n")],
    );
    assert_eq!(out.code, 2, "{out:?}");
    assert!(
        out.stdout.contains(&format!(
            "Delete account home {}?",
            sb.home().join(".codex-work").display()
        )),
        "{out:?}"
    );
    assert!(sb.home().join(".codex-work").exists());
}

#[test]
fn executor_models_shows_declaration_warnings_on_read() {
    let mut sb = sandbox();
    std::fs::write(
        sb.pacer_home().join("strategy.yaml"),
        BASE.replace(
            "  codex: {}",
            "  codex: {model: other, models: [{id: known, tier: unknown}]}",
        ),
    )
    .unwrap();
    // Codex's saved model list is absent, so no real agent listing is needed.
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli(&["executor", "models", "codex"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout
            .contains("runners.codex: default model \"other\" is not in models"),
        "{out:?}"
    );
    assert!(
        out.stdout
            .contains("runners.codex: model \"known\" is unrated (tier unknown)"),
        "{out:?}"
    );
}

/// A bounded loopback-only model listing, stopped and joined on drop.
struct ModelsServer {
    port: u16,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl ModelsServer {
    fn new() -> Self {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
            time::Duration,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let worker = std::thread::spawn(move || {
            while !signal.load(Ordering::Relaxed) {
                if let Ok((mut stream, _)) = listener.accept() {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut request = Vec::new();
                    let mut byte = [0];
                    while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                        if stream.read(&mut byte).unwrap_or(0) == 0 {
                            break;
                        }
                        request.push(byte[0]);
                    }
                    let body = r#"{"data":[{"id":"embed-large"},{"id":"coder","context_length":200000,"max_output_tokens":8192},{"id":"small"}]}"#;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });
        Self {
            port,
            stop,
            worker: Some(worker),
        }
    }
}
impl Drop for ModelsServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}
#[test]
fn terminal_endpoint_hides_key_selects_models_and_refreshes() {
    let mut sb = sandbox();
    let models = ModelsServer::new();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let url = format!("http://127.0.0.1:{}/v1", models.port);
    let out = sb.cli_pty(
        &["account", "add", "endpoint", "ep"],
        &[
            ("Base URL", "bad url"),
            ("Base URL", &url),
            ("Key storage", "file"),
            ("API key (hidden", "sk-c3-tty-private-fixture"),
            ("Models to use", "9"),
            ("Models to use", "1,2,1"),
            ("Context size", "invalid"),
            ("Output size", ""),
            ("Context size", "32K"),
            ("Output size", "2K"),
            ("Usage —", "invalid"),
            ("Usage —", "unmetered"),
            ("Test with a short task", "n"),
        ],
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("Hid 1 model"), "{out:?}");
    assert!(out.stdout.contains("Not tested: opencode#ep"), "{out:?}");
    assert!(
        !out.stdout.contains("sk-c3-tty-private-fixture"),
        "hidden input was echoed"
    );
    assert!(!out.stderr.contains("sk-c3-tty-private-fixture"));
    let saved = std::fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap();
    assert!(!saved.contains("sk-c3-tty-private-fixture"));
    let out = sb.cli_pty(
        &["account", "models", "ep", "--refresh"],
        &[("Models to use", "1")],
    );
    assert_eq!(out.code, 0, "{out:?}");
    let out = sb.cli(&["account", "models", "ep"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("200000"), "{out:?}");
    assert!(!out.stdout.contains("small"), "{out:?}");
    let out = sb.cli_pty(
        &["account", "add", "endpoint", "cancelled"],
        &[
            ("Base URL", &url),
            ("Key storage", "file"),
            ("API key (hidden", "\u{3}"),
        ],
    );
    assert_eq!(out.code, 2, "{out:?}");
    assert!(out.stdout.contains("cancelled"), "{out:?}");
    assert!(!sb.pacer_home().join("secrets/cancelled.key").exists());
    assert_eq!(sb.cli(&["runner", "rm", "opencode#ep"]).code, 0);
    let out = sb.cli(&["account", "rm", "ep", "--delete-key"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(!sb.pacer_home().join("secrets/ep.key").exists());
}

#[test]
fn terminal_adoption_uses_the_owning_operations_external_metadata() {
    let mut sb = sandbox();
    let models = ModelsServer::new();
    let strategy=BASE.replace("  codex: {kind: codex, usage: quota}","  codex: {kind: codex, usage: quota}\n  external: {kind: endpoint, usage: unmetered, model: fixture/coder}");
    std::fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    let config = sb.home().join(".config/opencode");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("opencode.json"),serde_json::json!({"provider":{"fixture":{"options":{"baseURL":format!("http://127.0.0.1:{}/v1",models.port)},"models":{"coder":{}}}}}).to_string()).unwrap();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli_pty(
        &["account", "edit", "external"],
        &[
            ("Adopt this provider?", "y"),
            ("Key storage", "none"),
            ("Usage —", ""),
            ("Test with a short task", "n"),
        ],
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("External OpenCode provider: fixture"),
        "{out:?}"
    );
    assert!(
        out.stdout.contains("Not tested: opencode#external"),
        "{out:?}"
    );
    let saved = std::fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap();
    assert!(saved.contains("connection:"), "{saved}");
}

#[test]
fn plugin_terminal_consent_rejects_without_grant_then_accepts() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let mut sb = sandbox();
    // A service can inherit its launcher's planner identity; explicit local-human
    // consent still uses cookie authority, while a plain bearer remains refused.
    sb.set_env("CODEX_THREAD_ID", "fixture-planner-thread");

    let root = sb.pacer_home().join("plugins");
    let dir = root.join("fx-consent");
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(dir.join("pacer-plugin.json"),serde_json::json!({"id":"fx-consent","version":"1.0.0","publisher":"fixture","host":">=1.13.0","tier":"free","entry":"run.sh","capabilities":[],"contributes":{"commands":[{"name":"inspect","summary":"Inspect."}]}}).to_string()).unwrap();
    fs::write(dir.join("run.sh"),r#"#!/bin/sh
while IFS= read -r line; do
 id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
 case "$line" in
 *'"method":"plugin.hello"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"%s","version":"1.0.0","protocol":"%s","contributes":[],"features":[]}}\n' "$id" "$PACER_PLUGIN_ID" "$PACER_PLUGIN_PROTOCOL";;
 *) printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id";;
 esac
done
"#).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli_pty(
        &["plugin", "enable", "fx-consent"],
        &[("Grant and enable? [y/N] ", "n")],
    );
    assert_eq!(out.code, 1, "{out:?}");
    assert!(out.stdout.contains("Commands: inspect."), "{out:?}");
    assert!(
        out.stdout.contains("Re-run with --yes to grant."),
        "{out:?}"
    );
    let out = sb.cli_pty(
        &["plugin", "enable", "fx-consent"],
        &[("Grant and enable? [y/N] ", "yes")],
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("fx-consent: idle"), "{out:?}");
    let out = sb.cli(&["plugin", "tools", "--json"]);
    assert_eq!(out.code, 0, "{out:?}");
    let rows: Value = serde_json::from_str(&out.stdout).unwrap();
    assert!(
        rows["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "fx-consent" && p["allowed"] == false),
        "{out:?}"
    );
    let refused = sb.http(
        &service,
        "plugin.tool.allow",
        serde_json::json!({"plugin":"fx-consent","allow":true}),
    );
    assert_eq!(refused.status, 403, "{}", refused.body);
    // Markers on the daemon are independent of the interactive caller.
    let before = fs::read(sb.pacer_home().join("plugin-tools.json")).ok();
    for (key, value) in [
        ("CODEX_THREAD_ID", "fixture"),
        ("CODEX_SANDBOX", "fixture"),
        ("CLAUDECODE", "1"),
        ("CURSOR_AGENT", "1"),
        ("OPENCODE", "1"),
        ("AI_AGENT", "1"),
        ("PACER_PLANNER_SESSION", "codex:fixture"),
        ("PACER_ROLE", "executor"),
        ("PACER_ROLE", "orchestrator"),
        ("PACER_WORK_GRANT", "pwg_fixture"),
        ("PACER_RUN_GRANT", "prg_fixture"),
    ] {
        sb.unset_env("CODEX_THREAD_ID");
        sb.set_env(key, value);
        let refused = sb.cli_pty(&["plugin", "tools", "fx-consent", "on"], &[]);
        assert_ne!(refused.code, 0, "{key}: {refused:?}");
        assert_eq!(
            fs::read(sb.pacer_home().join("plugin-tools.json")).ok(),
            before
        );
        sb.unset_env(key);
    }
    let refused = sb.cli(&["plugin", "tools", "fx-consent", "on"]);
    assert_ne!(refused.code, 0, "non-TTY: {refused:?}");
    let cwd = sb
        .pacer_home()
        .join("worktrees/repo/t-20261214-120000-abcd");
    fs::create_dir_all(&cwd).unwrap();
    let refused = sb.cli_pty_in(&cwd, &["plugin", "tools", "fx-consent", "on"], &[]);
    assert_ne!(refused.code, 0, "executor cwd: {refused:?}");
    let out = sb.cli_pty(&["plugin", "tools", "fx-consent", "on"], &[]);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.stdout.replace("\r\n", "\n"),
        "planner sessions may use the tools and commands of fx-consent\n"
    );
    assert_eq!(sb.cli(&["plugin", "disable", "fx-consent"]).code, 0);
    let out = sb.cli(&["plugin", "tools", "--json"]);
    assert!(
        out.stdout.contains("fx-consent"),
        "disabled command-only plugin vanished: {out:?}"
    );
    let out = sb.cli_pty(&["plugin", "tools", "fx-consent", "off"], &[]);
    assert_eq!(out.code, 0, "{out:?}");
}

#[cfg(feature = "test-seams")]
#[test]
fn terminal_picker_discovers_a_local_server_and_searches_models() {
    let mut sb = sandbox();
    let models = ModelsServer::new();
    sb.set_env(
        "PACER_TEST_CATALOG_URL",
        &format!("http://127.0.0.1:{}/catalog", models.port),
    );
    sb.set_env(
        "PACER_TEST_LOCAL_SERVER_PORTS",
        &format!("{},{}", models.port, models.port),
    );
    sb.stub_script("opencode", "#!/bin/sh\nexit 1\n");
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli_pty(
        &["account", "add"],
        &[
            ("What do you want to add?", "3"),
            ("> ", "1"),
            ("Model:", "/"),
            ("Search models", "small"),
            ("> ", "1"),
            ("Model:", ""),
            ("Name [", "local-model"),
            ("Test with a short task", "n"),
        ],
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("Running on this machine"), "{out:?}");
    assert!(
        out.stdout.contains("Not tested: opencode#local-model"),
        "{out:?}"
    );
}

#[test]
fn account_mutations_and_runner_remove_show_owner_diffs_and_delete_stored_key() {
    let mut sb = sandbox();
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli(&["account", "add", "codex", "work", "--no-login"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("@@ -"), "{out:?}");
    let out = sb.cli(&["account", "set", "work", "--allow-paid", "true"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("allow_paid false → true"), "{out:?}");
    assert!(
        out.stdout.contains("this can spend paid credits."),
        "{out:?}"
    );
    assert_eq!(sb.cli(&["runner", "add", "codex#work"]).code, 0);
    let out = sb.cli(&["runner", "rm", "codex#work"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("@@ -"), "{out:?}");
    assert_eq!(sb.cli(&["account", "rm", "work"]).code, 0);
}

#[test]
fn opencode_provider_account_creation_qualifies_model_and_renders_spend_cap() {
    let mut sb = sandbox();
    sb.stub_script("opencode", "#!/bin/sh\ncase \"$1\" in\nauth) printf '[{\"id\":\"fixture\",\"name\":\"Fixture\"}]';;\nmodels) printf 'fixture/coder\\nfixture/small\\n';;\n*) exit 97;;\nesac\n");
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli(&[
        "account",
        "add",
        "opencode",
        "fixture",
        "--model",
        "coder",
        "--usage",
        "metered",
        "--cap-usd",
        "10",
        "--no-test",
    ]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout
            .contains("Not tested: opencode#fixture (fixture/coder) · cap $10/week"),
        "{out:?}"
    );
    let out = sb.cli(&["runner", "list", "--json"]);
    let rows: Value = serde_json::from_str(&out.stdout).unwrap();
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == "opencode#fixture" && r["model"] == "fixture/coder"),
        "{out:?}"
    );
    let out = sb.cli(&[
        "account",
        "add",
        "opencode",
        "fixture",
        "--model",
        "fixture/coder",
        "--name",
        "second",
        "--no-test",
    ]);
    assert_eq!(out.code, 0, "{out:?}");
    let out = sb.cli(&[
        "account",
        "add",
        "opencode",
        "unsigned",
        "--model",
        "coder",
        "--no-test",
    ]);
    assert_eq!(out.code, 2, "{out:?}");
    assert!(
        out.stderr.contains("OpenCode is not signed in to unsigned"),
        "{out:?}"
    );
}

#[test]
fn bare_account_and_executor_list_use_native_status_parts_without_a_service() {
    let mut sb = sandbox();
    sb.set_env("PACER_API", "inprocess");
    let out = sb.cli(&["account", "add", "codex", "work", "--no-login"]);
    assert_eq!(out.code, 0, "{out:?}");
    let out = sb.cli(&["account", "list", "--json"]);
    assert_eq!(out.code, 0, "{out:?}");
    let rows: Value = serde_json::from_str(&out.stdout).unwrap();
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "work" && r.get("signin_command").is_none()),
        "{out:?}"
    );
    let out = sb.cli(&["executor", "list"]);
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("codex:"), "{out:?}");
    assert!(!sb.marker_present());
}

#[cfg(feature = "test-seams")]
#[test]
fn terminal_provider_search_connects_then_creates_an_account_through_the_owner() {
    let mut sb = sandbox();
    let models = ModelsServer::new();
    sb.set_env(
        "PACER_TEST_CATALOG_URL",
        &format!("http://127.0.0.1:{}/catalog", models.port),
    );
    // Local probes hit an owned, closed port instead of a real local model server.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    sb.set_env("PACER_TEST_LOCAL_SERVER_PORTS", &format!("{port},{port}"));
    let cache = sb.pacer_home().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("models.json"),serde_json::json!({"fetchedAt":4_000_000_000.0,"providers":{"fixture":{"id":"fixture","name":"Fixture","env":[],"api":null,"models":[{"id":"coder","name":"Coder","toolCall":true,"input":["text"],"output":["text"],"context":128000,"outputLimit":16000,"costIn":1,"costOut":2,"release":null}]}}}).to_string()).unwrap();
    sb.stub_script("opencode",r#"#!/bin/sh
case "$1" in
 auth)
  if [ "$2" = login ]; then : > "$HOME/provider-signed"; exit 0; fi
  if [ -f "$HOME/provider-signed" ]; then printf '[{"id":"fixture","name":"Fixture"}]'; else printf '[]'; fi;;
 models) printf 'fixture/coder\n';;
 *) exit 97;;
esac
"#);
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let out = sb.cli_pty(
        &["account", "add"],
        &[
            ("What do you want to add?", "3"),
            ("> ", "1"),
            ("Search providers", "fixture"),
            ("> ", "1"),
            ("Model:", ""),
            ("Weekly spend cap", "12"),
            ("Name [fixture]", ""),
            ("Test with a short task", "n"),
        ],
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout
            .contains("Not tested: opencode#fixture (fixture/coder) · cap $12/week"),
        "{out:?}"
    );
    assert!(sb.home().join("provider-signed").exists());
}

#[test]
fn paid_overflow_refuses_roleless_executor_cwd_in_both_client_modes() {
    for service_backed in [false, true] {
        let mut sb = sandbox();
        let service = service_backed.then(|| sb.serve());
        if let Some(service) = &service {
            sb.set_env("PACER_PORT", &service.port.to_string());
        } else {
            sb.set_env("PACER_API", "inprocess");
        }
        let path = sb.pacer_home().join("strategy.yaml");
        let before = std::fs::read(&path).unwrap();
        let cwd = sb
            .pacer_home()
            .join("worktrees/repo/t-20261214-120000-abcd");
        std::fs::create_dir_all(&cwd).unwrap();
        let out = sb.cli_in(&cwd, &["account", "set", "claude", "--allow-paid", "true"]);
        assert_ne!(out.code, 0, "service={service_backed}: {out:?}");
        assert!(out.stderr.contains("paid credits"), "{out:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let out = sb.cli_in(
            &cwd,
            &[
                "api",
                "call",
                "account.set",
                "--params",
                r#"{"name":"claude","allow_paid":true}"#,
            ],
        );
        assert_ne!(
            out.code, 0,
            "API spelling service={service_backed}: {out:?}"
        );
        assert!(out.stderr.contains("paid credits"), "{out:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let out = sb.cli_in(&cwd, &["account", "set", "claude", "--allow-paid", "false"]);
        assert_eq!(out.code, 0, "disabling remains allowed: {out:?}");
    }
}

#[test]
fn core_on_tools_lists_disabled_command_only_plugins_through_typescript() {
    let mut opts = Opts::core_on();
    opts.strategy_yaml = Some(BASE.into());
    let mut sb = Sandbox::new(opts);
    // Keep a core-on service running; its tool-list reply has no CLI inventory.
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let bun = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("bun"))
        .find(|p| p.is_file())
        .unwrap();
    let entry = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src/cli.ts");
    sb.set_env(
        "PACER_CORE_ARGV",
        &serde_json::json!([bun, entry]).to_string(),
    );
    let dir = sb.pacer_home().join("plugins/fx-disabled");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("pacer-plugin.json"),
        serde_json::json!({
            "id":"fx-disabled", "version":"1.0.0", "publisher":"fixture", "host":">=1.13.0",
            "tier":"free", "entry":"never-start.sh", "capabilities":[],
            "contributes":{"commands":[{"name":"inspect","summary":"Inspect."}]}
        })
        .to_string(),
    )
    .unwrap();
    let tool_dir = sb.pacer_home().join("plugins/fx-opted");
    std::fs::create_dir_all(&tool_dir).unwrap();
    std::fs::write(tool_dir.join("pacer-plugin.json"), serde_json::json!({
        "id":"fx-opted", "version":"1.0.0", "publisher":"fixture", "host":">=1.13.0",
        "tier":"free", "entry":"never-start.sh", "capabilities":[],
        "contributes":{"mcpTools":[{"name":"inspect","description":"Inspect.","inputSchema":{"type":"object"}}]}
    }).to_string()).unwrap();
    std::fs::write(
        sb.pacer_home().join("plugin-tools.json"),
        r#"{"v":1,"planner":["fx-opted"]}"#,
    )
    .unwrap();
    let out = sb.cli(&["plugin", "tools", "--json"]);
    assert_eq!(out.code, 0, "{out:?}");
    let rows: Value = serde_json::from_str(&out.stdout).unwrap();
    assert!(
        rows["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "fx-opted" && p["allowed"] == true),
        "{out:?}"
    );
    assert!(
        rows["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "fx-disabled" && p["allowed"] == false),
        "{out:?}"
    );
}
