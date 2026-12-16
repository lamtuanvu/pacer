//! S2.5 scenarios over the real binary with `PACER_CORE=off`: `account.add`, `account.edit`,
//! `account.adopt`, `account.remove` and `account.list` are answered natively. Agents are scripts
//! first on `PATH`, servers are stubs on 127.0.0.1, and no Keychain is read (file keys only; the
//! Keychain scenario needs the `test-seams` build, which looks the `security` tool up on `PATH`).
use pacer_acceptance::{Opts, Rpc, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

const KEY: &str = "sk-endpoint-0123456789SECRET";
const BASE: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const MODELS: &str = r#"[{"id": "m1", "context": 1000, "output": 100, "tools": true}]"#;

fn sandbox() -> Sandbox {
    sandbox_with(Opts::core_off())
}

fn sandbox_with(opts: Opts) -> Sandbox {
    let mut sb = Sandbox::new(opts);
    // Never merge a login-shell PATH: no real agent CLI can be resolved.
    sb.set_env("PACER_LOGIN_ENV", "off");
    // A path that is not a checkout or a temp directory: the status-line wiring accepts it.
    sb.set_env("PACER_BIN", "/opt/pacer/bin/pacer");
    fs::write(sb.pacer_home().join("strategy.yaml"), BASE).unwrap_or_else(|e| panic!("{e}"));
    sb
}

fn call(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn refused(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert!(reply.status >= 400, "{op} should fail: {}", reply.body);
    reply.json()["error"].clone()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0)
}

fn strategy(sb: &Sandbox) -> String {
    fs::read_to_string(sb.pacer_home().join("strategy.yaml")).unwrap_or_default()
}

/// Every file under the sandbox except `allowed`, searched for `needle`.
fn assert_absent(sb: &Sandbox, needle: &str, allowed: &Path) {
    let root = sb
        .home()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_symlink() {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if path != allowed
                && fs::read(&path).is_ok_and(|b| String::from_utf8_lossy(&b).contains(needle))
            {
                panic!("{needle} found in {}", path.display());
            }
        }
    }
}

/// The core was never reached for any account operation.
fn assert_no_core_reach(sb: &Sandbox) {
    let skips = sb.core_skips();
    assert!(skips.iter().all(|s| !s.contains("account")), "{skips:?}");
}

/// S2.5 scenario 1: a Codex account at a new folder is private, in the strategy and listed signed out.
#[test]
fn s1_a_codex_add_makes_a_private_home_and_the_list_shows_it_signed_out() {
    let sb = sandbox();
    let service = sb.serve();
    let reply = call(
        &sb,
        &service,
        "account.add",
        json!({"kind": "codex", "name": "work"}),
    );
    let folder = sb.home().join(".codex-work");
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(reply["account"]["name"], "work");
    assert!(strategy(&sb).contains("work:"), "{}", strategy(&sb));
    let list = call(&sb, &service, "account.list", json!({}));
    let row = list
        .as_array()
        .unwrap_or_else(|| panic!("{list}"))
        .iter()
        .find(|r| r["name"] == "work")
        .unwrap_or_else(|| panic!("{list}"));
    assert_eq!(row["signedIn"], false);
    assert_eq!(row["label"], "work");
    assert_eq!(row["folder"], json!(folder.display().to_string()));
    assert!(
        row["signin_command"]
            .as_str()
            .unwrap_or("")
            .contains("codex login"),
        "{row}"
    );
    assert!(
        row["usageReading"].is_object() && row["usageCheck"].is_object(),
        "{row}"
    );
    assert_no_core_reach(&sb);
}

/// S2.5 scenario 2: the Claude status line is wired, and a telemetry problem never fails the add.
#[test]
fn s2_a_claude_add_wires_the_status_line_and_survives_a_telemetry_problem() {
    let mut sb = sandbox();
    let service = sb.serve();
    call(
        &sb,
        &service,
        "account.add",
        json!({"kind": "claude", "name": "c2"}),
    );
    let settings: Value = serde_json::from_str(
        &fs::read_to_string(sb.home().join(".claude-c2/settings.json")).unwrap_or_default(),
    )
    .unwrap_or_default();
    assert_eq!(
        settings["statusLine"]["command"],
        "/opt/pacer/bin/pacer statusline"
    );
    drop(service);
    // No stable pacer binary: nothing is wired, and the add is a success all the same.
    sb.set_env("PACER_BIN", "/var/folders/x/pacer");
    let service = sb.serve();
    let reply = call(
        &sb,
        &service,
        "account.add",
        json!({"kind": "claude", "name": "c3"}),
    );
    assert_eq!(reply["account"]["name"], "c3");
    assert!(!sb.home().join(".claude-c3/settings.json").exists());
    assert!(strategy(&sb).contains("c3:"));
}

/// S2.5 scenario 3: removal refuses an account in use and another account's home; nothing changes.
#[test]
fn s3_remove_refuses_in_use_accounts_and_shared_homes_and_changes_nothing() {
    let sb = sandbox();
    let service = sb.serve();
    let before = strategy(&sb);
    let error = refused(&sb, &service, "account.remove", json!({"name": "claude"}));
    assert_eq!(error["code"], "conflict");
    assert_eq!(strategy(&sb), before);
    call(
        &sb,
        &service,
        "account.add",
        json!({"kind": "codex", "name": "a"}),
    );
    let shared = sb.home().join(".codex-a");
    let text = strategy(&sb).replace(
        "accounts:\n",
        &format!(
            "accounts:\n  b: {{kind: codex, home: {}}}\n",
            shared.display()
        ),
    );
    fs::write(sb.pacer_home().join("strategy.yaml"), &text).unwrap_or_else(|e| panic!("{e}"));
    let error = refused(
        &sb,
        &service,
        "account.remove",
        json!({"name": "b", "delete_home": true}),
    );
    assert_eq!(error["code"], "invalid_input");
    assert!(shared.is_dir());
    assert_eq!(strategy(&sb), text);
    // Its own home goes with the account once nobody shares it.
    call(&sb, &service, "account.remove", json!({"name": "b"}));
    let reply = call(
        &sb,
        &service,
        "account.remove",
        json!({"name": "a", "delete_home": true}),
    );
    assert_eq!(reply["removed"], true);
    assert!(!shared.exists());
    assert!(!strategy(&sb).contains("  a:"));
    assert_no_core_reach(&sb);
}

/// S2.5 scenario 4: Orca inputs are refused, whatever else is in the request.
#[test]
fn s4_orca_inputs_are_refused_not_allowed() {
    let sb = sandbox();
    let service = sb.serve();
    let before = strategy(&sb);
    for params in [
        json!({"kind": "claude", "name": "o", "orca": "id-1"}),
        json!({"kind": "codex", "name": "o", "source": "orca"}),
    ] {
        let error = refused(&sb, &service, "account.add", params);
        assert_eq!(error["code"], "not_allowed");
        assert_eq!(error["message"], "orca not available in this build");
    }
    assert_eq!(strategy(&sb), before);
    assert!(!sb.home().join(".claude-o").exists());
}

fn opencode_ok(sb: &Sandbox) {
    sb.stub_script("opencode", "#!/bin/sh\nprintf ok > hello.txt\n");
}

/// S2.5 scenario 5: the key lands in the chosen store; no response, log or state holds it; the
/// endpoint state is reset (or tested) by the write.
#[test]
fn s5_an_endpoint_key_lands_in_the_store_and_nowhere_else() {
    let sb = sandbox();
    opencode_ok(&sb);
    let service = sb.serve();
    let params = json!({"kind": "endpoint", "name": "ep", "base_url": "http://127.0.0.1:9/v1",
        "key_source": "file", "key": KEY, "usage": "unmetered", "test": false,
        "models": serde_json::from_str::<Value>(MODELS).unwrap_or_default()});
    let reply = call(&sb, &service, "account.add", params);
    assert_eq!(reply["state"], "not_tested");
    assert_eq!(reply["account"]["connection"]["key"], "present");
    assert!(!reply.to_string().contains(KEY));
    let key = sb.pacer_home().join("secrets/ep.key");
    assert_eq!(fs::read_to_string(&key).unwrap_or_default(), KEY);
    assert_eq!(mode(&key), 0o600);
    let state =
        fs::read_to_string(sb.pacer_home().join("endpoints/state.json")).unwrap_or_default();
    assert!(state.contains("not_tested"), "{state}");
    // `test: true` runs the stub task: ready, and the key still appears nowhere else.
    let reply = call(
        &sb,
        &service,
        "account.edit",
        json!({"name": "ep", "test": true}),
    );
    assert_eq!(reply["state"], "ready");
    let list = call(&sb, &service, "account.list", json!({}));
    let row = list
        .as_array()
        .unwrap_or_else(|| panic!("{list}"))
        .iter()
        .find(|r| r["name"] == "ep")
        .unwrap_or_else(|| panic!("{list}"));
    assert_eq!(row["state"], "ready");
    assert!(!list.to_string().contains(KEY));
    // A new key through `edit` replaces the stored one and resets the state.
    let reply = call(
        &sb,
        &service,
        "account.edit",
        json!({"name": "ep", "key": "sk-endpoint-9999999999OTHER"}),
    );
    assert_eq!(reply["state"], "not_tested");
    assert_eq!(
        fs::read_to_string(&key).unwrap_or_default(),
        "sk-endpoint-9999999999OTHER"
    );
    assert_absent(&sb, KEY, &key);
    assert_absent(&sb, "sk-endpoint-9999999999OTHER", &key);
    assert_no_core_reach(&sb);
}

/// S2.5 scenario 6: when the folder cannot be made after the strategy edit validated, no half
/// account remains.
#[test]
fn s6_a_failed_folder_leaves_no_half_account() {
    let sb = sandbox();
    let service = sb.serve();
    fs::write(sb.home().join("blocker"), "x").unwrap_or_else(|e| panic!("{e}"));
    let before = strategy(&sb);
    let error = refused(
        &sb,
        &service,
        "account.add",
        json!({"kind": "codex", "name": "half", "home": "~/blocker/home"}),
    );
    assert_eq!(error["code"], "invalid_input");
    assert_eq!(strategy(&sb), before);
    let list = call(&sb, &service, "account.list", json!({}));
    assert!(
        list.as_array()
            .unwrap_or_else(|| panic!("{list}"))
            .iter()
            .all(|r| r["name"] != "half")
    );
}

/// `account.adopt` takes an external OpenCode provider's URL and models under a new key.
#[test]
fn an_external_provider_is_adopted_with_a_file_key() {
    let sb = sandbox();
    let cfg = sb.home().join(".config/opencode");
    fs::create_dir_all(&cfg).unwrap_or_else(|e| panic!("{e}"));
    fs::write(cfg.join("opencode.json"), r#"{"provider": {"ext": {"options": {"baseURL": "http://127.0.0.1:9/v1"}, "models": {"mx": {}}}}}"#).unwrap_or_else(|e| panic!("{e}"));
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\n  ext: {kind: endpoint, usage: unmetered, model: ext/mx}\nrunners:\n  claude-code: {}\n  \"opencode#ext\": {model: ext/mx}\n").unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let reply = call(
        &sb,
        &service,
        "account.adopt",
        json!({"name": "ext", "key_source": "file", "key": KEY}),
    );
    assert_eq!(reply["account"]["connection"]["models"][0]["id"], "mx");
    let key = sb.pacer_home().join("secrets/ext.key");
    assert_eq!(fs::read_to_string(&key).unwrap_or_default(), KEY);
    assert_absent(&sb, KEY, &key);
}

/// The Keychain store, behind the `security` tool the `test-seams` build looks up on `PATH`.
#[cfg(feature = "test-seams")]
#[test]
fn a_keychain_key_is_written_through_the_security_stub_only() {
    let sb = sandbox();
    let store = sb.scratch("keychain");
    sb.stub_script(
        "security",
        &format!(
            "#!/bin/sh\nD='{}'\ncase \"$1\" in\n  -i) read line; hex=\"${{line##* -X }}\"; printf %s \"$hex\" > \"$D/item\"; exit 0;;\n  find-generic-password) [ -f \"$D/item\" ] || exit 44\n    case \" $* \" in *\" -w \"*) xxd -r -p \"$D/item\"; echo;; esac; exit 0;;\n  delete-generic-password) rm -f \"$D/item\"; exit 0;;\nesac\nexit 1\n",
            store.display()
        ),
    );
    let service = sb.serve();
    let params = json!({"kind": "endpoint", "name": "kc", "base_url": "http://127.0.0.1:9/v1",
        "key_source": "keychain", "key": KEY, "usage": "unmetered", "test": false,
        "models": serde_json::from_str::<Value>(MODELS).unwrap_or_default()});
    let reply = call(&sb, &service, "account.add", params);
    assert_eq!(reply["account"]["connection"]["key"], "present");
    assert!(!sb.pacer_home().join("secrets/kc.key").exists());
    assert!(store.join("item").is_file());
    assert!(!reply.to_string().contains(KEY));
}

/// A stdio door with the fake core running: `hello` done, native account ops answered natively.
fn stdio_core_on() -> (Sandbox, Rpc) {
    let sb = sandbox_with(Opts::core_on());
    opencode_ok(&sb);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    (sb, rpc)
}

fn rpc_ok(rpc: &mut Rpc, op: &str, params: Value) -> Value {
    let reply = rpc.call(op, params);
    assert!(reply["error"].is_null(), "{op}: {reply}");
    reply["result"].clone()
}

/// With the core running, a stdio Codex add is not refused for a missing sync bridge: it is made,
/// synchronized and answered with its list row.
#[test]
fn stdio_with_a_core_a_codex_add_replies_with_its_list_row() {
    let (sb, mut rpc) = stdio_core_on();
    let reply = rpc_ok(
        &mut rpc,
        "account.add",
        json!({"kind": "codex", "name": "work"}),
    );
    let folder = sb.home().join(".codex-work");
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(reply["account"]["name"], "work", "{reply}");
    assert_eq!(reply["account"]["signedIn"], false, "{reply}");
    assert_eq!(
        reply["account"]["folder"],
        json!(folder.display().to_string())
    );
    assert!(strategy(&sb).contains("work:"), "{}", strategy(&sb));
}

/// With the core running, a stdio endpoint add with a key stores it privately and never echoes it.
#[test]
fn stdio_with_a_core_an_endpoint_add_stores_its_key_and_echoes_nothing() {
    let (sb, mut rpc) = stdio_core_on();
    let params = json!({"kind": "endpoint", "name": "ep", "base_url": "http://127.0.0.1:9/v1",
        "key_source": "file", "key": KEY, "usage": "unmetered", "test": false,
        "models": serde_json::from_str::<Value>(MODELS).unwrap_or_default()});
    let reply = rpc_ok(&mut rpc, "account.add", params);
    assert_eq!(reply["state"], "not_tested", "{reply}");
    assert_eq!(reply["account"]["connection"]["key"], "present", "{reply}");
    assert!(!reply.to_string().contains(KEY));
    let key = sb.pacer_home().join("secrets/ep.key");
    assert_eq!(fs::read_to_string(&key).unwrap_or_default(), KEY);
    assert_eq!(mode(&key), 0o600);
    assert_absent(&sb, KEY, &key);
}

/// With the core running, stdio edit, adopt and remove reach the same native handlers.
#[test]
fn stdio_with_a_core_edit_adopt_and_remove_are_native() {
    let (sb, mut rpc) = stdio_core_on();
    let key = sb.pacer_home().join("secrets/ep.key");
    rpc_ok(
        &mut rpc,
        "account.add",
        json!({"kind": "endpoint", "name": "ep", "base_url": "http://127.0.0.1:9/v1",
            "key_source": "file", "key": KEY, "usage": "unmetered", "test": false,
            "models": serde_json::from_str::<Value>(MODELS).unwrap_or_default()}),
    );
    let edited = rpc_ok(
        &mut rpc,
        "account.edit",
        json!({"name": "ep", "key": "sk-endpoint-9999999999OTHER"}),
    );
    assert_eq!(edited["state"], "not_tested", "{edited}");
    assert_eq!(
        fs::read_to_string(&key).unwrap_or_default(),
        "sk-endpoint-9999999999OTHER"
    );
    rpc_ok(
        &mut rpc,
        "account.add",
        json!({"kind": "codex", "name": "spare"}),
    );
    let removed = rpc_ok(&mut rpc, "account.remove", json!({"name": "spare"}));
    assert_eq!(removed["removed"], true, "{removed}");
    assert!(!strategy(&sb).contains("spare:"), "{}", strategy(&sb));
}

/// With the core running, a stdio adopt of an external provider is native too.
#[test]
fn stdio_with_a_core_adopt_is_native() {
    let (sb, mut rpc) = stdio_core_on();
    let cfg = sb.home().join(".config/opencode");
    fs::create_dir_all(&cfg).unwrap_or_else(|e| panic!("{e}"));
    fs::write(cfg.join("opencode.json"), r#"{"provider": {"ext": {"options": {"baseURL": "http://127.0.0.1:9/v1"}, "models": {"mx": {}}}}}"#).unwrap_or_else(|e| panic!("{e}"));
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\n  ext: {kind: endpoint, usage: unmetered, model: ext/mx}\nrunners:\n  claude-code: {}\n  \"opencode#ext\": {model: ext/mx}\n").unwrap_or_else(|e| panic!("{e}"));
    let reply = rpc_ok(
        &mut rpc,
        "account.adopt",
        json!({"name": "ext", "key_source": "file", "key": KEY}),
    );
    assert_eq!(reply["account"]["connection"]["models"][0]["id"], "mx");
    let key = sb.pacer_home().join("secrets/ext.key");
    assert_eq!(fs::read_to_string(&key).unwrap_or_default(), KEY);
    assert_absent(&sb, KEY, &key);
}

/// S1.15.9e: the reply of an account write is the TypeScript reply plus the strategy `diff` the
/// command line prints. `{account}` for an add, `{removed: true}` for a remove.
#[test]
fn the_write_replies_carry_the_typescript_fields_and_an_additive_diff() {
    let sb = sandbox();
    let service = sb.serve();
    let added = call(
        &sb,
        &service,
        "account.add",
        json!({"kind": "codex", "name": "work"}),
    );
    let mut keys: Vec<String> = added
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    assert_eq!(keys, ["account", "diff"], "{added}");
    assert_eq!(added["account"]["name"], "work");
    assert!(
        added["diff"]
            .as_str()
            .is_some_and(|d| d.contains("+  work:")),
        "{added}"
    );
    let removed = call(
        &sb,
        &service,
        "account.remove",
        json!({"name": "work", "delete_home": true}),
    );
    let mut keys: Vec<String> = removed
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    assert_eq!(keys, ["diff", "removed"], "{removed}");
    assert_eq!(removed["removed"], true);
    assert_no_core_reach(&sb);
}

/// S1.15.9e (R7a): with the core off a legacy `providers:` strategy is refused by every account
/// operation with the code, text and migration hint `config.get` answers, and nothing is
/// converted or written. A refused input is `invalid_input`, never `unavailable`.
#[test]
fn a_legacy_providers_strategy_is_refused_like_config_get_with_the_core_off() {
    let sb = sandbox();
    let legacy = "planner: claude-code\nproviders:\n  claude-code: {}\n  codex: {}\n";
    fs::write(sb.pacer_home().join("strategy.yaml"), legacy).unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let reference = refused(&sb, &service, "config.get", json!({}));
    assert_eq!(reference["code"], "invalid_input", "{reference}");
    let endpoint = json!({"name": "ep", "kind": "endpoint", "base_url": "https://ep.test/v1",
        "key_source": "none", "models": [{"id": "m1", "context": 1000, "output": 100, "tools": true}],
        "usage": "unmetered", "test": false});
    for (op, params) in [
        ("account.add", json!({"kind": "codex", "name": "work"})),
        ("account.add", endpoint),
        ("account.edit", json!({"name": "ep", "usage": "metered"})),
        ("account.remove", json!({"name": "codex"})),
        (
            "account.adopt",
            json!({"name": "ext", "key_source": "file", "key": "sk-test-key"}),
        ),
        ("account.models", json!({"name": "ep"})),
        ("account.test", json!({"name": "ep"})),
        ("account.set", json!({"name": "codex", "allow_paid": true})),
    ] {
        let error = refused(&sb, &service, op, params);
        assert_eq!(error["code"], reference["code"], "{op}: {error}");
        assert_eq!(error["hint"], reference["hint"], "{op}: {error}");
        assert!(
            error["message"]
                .as_str()
                .unwrap_or_default()
                .contains("the legacy `providers:` schema is no longer supported"),
            "{op}: {error}"
        );
    }
    assert_eq!(strategy(&sb), legacy, "the strategy must not be converted");
    assert!(
        !sb.pacer_home()
            .join("strategy.yaml.pre-accounts.bak")
            .exists()
    );
    assert_no_core_reach(&sb);
}

/// S1.15.9e: an input only the TypeScript core words a refusal for answers `invalid_input` with
/// the core off (the core-on door forwards it), and the sandbox sees no core reach.
#[test]
fn an_account_input_the_schema_refuses_is_invalid_input_with_the_core_off() {
    let sb = sandbox();
    let service = sb.serve();
    for (op, params) in [
        ("account.remove", json!({"name": 5})),
        ("account.remove", json!({})),
        ("account.add", json!({"kind": "endpoint", "name": "x"})),
        ("account.edit", json!({"name": "claude", "models": []})),
        ("account.adopt", json!({"name": "claude"})),
    ] {
        let error = refused(&sb, &service, op, params);
        assert_eq!(error["code"], "invalid_input", "{op}: {error}");
    }
    assert_no_core_reach(&sb);
}
