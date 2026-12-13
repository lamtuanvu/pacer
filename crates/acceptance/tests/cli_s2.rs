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
