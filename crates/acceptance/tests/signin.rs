//! S2.8 scenarios over the real binary: `account.signin` is answered natively with the core off
//! (headless command text, refusals, one delayed usage refresh) and, over stdio with the fake
//! core running, refuses natively while a valid sign-in is the core's. Agents are stubs first on
//! `PATH`; no real `claude` or `codex` runs, and the login-shell `PATH` is never merged.
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Recipe, Rpc, Sandbox, Service};
use serde_json::{Value, json};
use std::fs;

fn strategy(extra: &str) -> String {
    format!(
        "planner: claude-code\naccounts:\n  claude: {{kind: claude, usage: quota}}\n  codex: {{kind: codex}}\n  ep: {{kind: endpoint, base_url: \"http://127.0.0.1:9/v1\", usage: unmetered}}\n{extra}runners:\n  claude-code: {{}}\n  codex: {{}}\nrouting:\n  - default: [codex]\n"
    )
}

fn sandbox_with(opts: Opts, extra: &str) -> Sandbox {
    let mut sb = Sandbox::new(opts);
    sb.set_env("PACER_LOGIN_ENV", "off");
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy(extra)).unwrap();
    sb.stub("codex", Recipe::Ok);
    // A headless host: no terminal app or tmux can open, whatever this machine has installed.
    for name in ["x-terminal-emulator", "tmux", "open"] {
        sb.stub_script(name, "#!/bin/sh\nexit 97\n");
    }
    sb
}

fn off(extra: &str) -> Sandbox {
    sandbox_with(Opts::core_off(), extra)
}

fn http(sb: &Sandbox, service: &Service, op: &str, params: Value) -> (u16, Value) {
    let reply = sb.http(service, op, params);
    (reply.status, reply.json())
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let (status, body) = http(sb, service, op, params);
    assert_eq!(status, 200, "{op}: {body}");
    body["result"].clone()
}

fn no_core_reach(sb: &Sandbox) {
    assert!(
        sb.core_skips().iter().all(|s| !s.contains("account")),
        "{:?}",
        sb.core_skips()
    );
}

/// What a shell makes of `command` with its program swapped for `printenv <var>`.
fn shell_value(command: &str, program: &str, var: &str) -> String {
    let probe = command.strip_suffix(program).unwrap();
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{probe}printenv {var}"))
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

const HOSTILE: &str = "it's $HOME `id`\nnew line \"q\"";

fn hostile_accounts(sb: &Sandbox) -> (String, String) {
    let claude = format!("{}/claude {HOSTILE}", sb.home().display());
    let codex = format!("{}/codex {HOSTILE}", sb.home().display());
    (claude, codex)
}

fn hostile_yaml(sb: &Sandbox) -> String {
    let (claude, codex) = hostile_accounts(sb);
    format!(
        "  hc: {{kind: claude, home: {}}}\n  hx: {{kind: codex, home: {}}}\n",
        serde_json::to_string(&claude).unwrap(),
        serde_json::to_string(&codex).unwrap()
    )
}

/// Scenario 1 over HTTP: the headless reply is the login command with the folder quoted for the
/// shell, and the shell reads the exact folder back.
#[test]
fn s1_headless_http_replies_with_the_quoted_login_command() {
    let sb = off("");
    let extra = hostile_yaml(&sb);
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy(&extra)).unwrap();
    let service = sb.serve();
    let home = sb.home().display().to_string();
    let default = ok(&sb, &service, "account.signin", json!({"name": "claude"}));
    assert_eq!(
        default,
        json!({"opened": false, "target": "none", "command": format!("CLAUDE_CONFIG_DIR={home}/.claude claude")})
    );
    let codex = ok(
        &sb,
        &service,
        "account.signin",
        json!({"name": "codex", "target": "tmux"}),
    );
    assert_eq!(
        codex["command"],
        json!(format!("CODEX_HOME={home}/.codex codex login"))
    );
    let (claude_dir, codex_dir) = hostile_accounts(&sb);
    let reply = ok(&sb, &service, "account.signin", json!({"name": "hc"}));
    let command = reply["command"].as_str().unwrap();
    assert_eq!(
        shell_value(command, "claude", "CLAUDE_CONFIG_DIR"),
        format!("{claude_dir}\n")
    );
    let reply = ok(&sb, &service, "account.signin", json!({"name": "hx"}));
    let command = reply["command"].as_str().unwrap();
    assert_eq!(
        shell_value(command, "codex login", "CODEX_HOME"),
        format!("{codex_dir}\n")
    );
    no_core_reach(&sb);
}

/// Scenario 1 over stdio, core off.
#[test]
fn s1_headless_stdio_replies_with_the_login_command() {
    let sb = off("");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("account.signin", json!({"name": "codex"}));
    assert!(reply["error"].is_null(), "{reply}");
    let home = sb.home().display().to_string();
    assert_eq!(
        reply["result"],
        json!({"opened": false, "target": "none", "command": format!("CODEX_HOME={home}/.codex codex login")})
    );
    no_core_reach(&sb);
}

/// An HTTP error is `{code, message}`; a stdio one is JSON-RPC with the code under `data`.
fn refusal(error: &Value, code: &str, message: &str) {
    let found = error["data"]["code"].as_str().or(error["code"].as_str());
    assert_eq!(found, Some(code), "{error}");
    assert_eq!(error["message"], message, "{error}");
}

/// Scenario 2 over HTTP: unknown is `invalid_input`, an endpoint account `not_allowed`.
#[test]
fn s2_refusals_over_http() {
    let sb = off("");
    let service = sb.serve();
    let (status, body) = http(&sb, &service, "account.signin", json!({"name": "nobody"}));
    assert!(status >= 400, "{body}");
    refusal(&body["error"], "invalid_input", "unknown account: nobody");
    let (status, body) = http(&sb, &service, "account.signin", json!({"name": "ep"}));
    assert!(status >= 400, "{body}");
    refusal(
        &body["error"],
        "not_allowed",
        "account ep has no supported login",
    );
    no_core_reach(&sb);
}

/// Scenario 2 over stdio, core off and with the fake core running: the refusals are native in
/// both; with the core running a valid sign-in is the core's (it opens the terminal).
#[test]
fn s2_refusals_over_stdio_with_and_without_a_core() {
    let sb = off("");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    refusal(
        &rpc.call("account.signin", json!({"name": "nobody"}))["error"],
        "invalid_input",
        "unknown account: nobody",
    );
    refusal(
        &rpc.call("account.signin", json!({"name": "ep"}))["error"],
        "not_allowed",
        "account ep has no supported login",
    );
    no_core_reach(&sb);

    let sb = sandbox_with(Opts::core_on(), "");
    let mut rpc: Rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    refusal(
        &rpc.call("account.signin", json!({"name": "nobody"}))["error"],
        "invalid_input",
        "unknown account: nobody",
    );
    refusal(
        &rpc.call("account.signin", json!({"name": "ep"}))["error"],
        "not_allowed",
        "account ep has no supported login",
    );
    let valid = rpc.call("account.signin", json!({"name": "codex"}));
    assert_eq!(valid["result"]["forwarded"], true, "{valid}");
}

#[cfg(feature = "test-seams")]
fn usage_entries(sb: &Sandbox) -> Vec<String> {
    // The usage ledger (ADR 0035): one file per owner.
    let dir = sb.pacer_home().join("usage/codex");
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| fs::read_to_string(e.path()).ok())
        .collect()
}

fn refreshes(sb: &Sandbox) -> usize {
    sb.stderr_lines()
        .iter()
        .filter(|l| l.contains("account.signin: usage refresh of codex"))
        .count()
}

fn write_login(sb: &Sandbox, at: f64) {
    let home = sb.home();
    let rollout = home.join(".codex/sessions/2026/01/01/rollout-a.jsonl");
    fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    let line = json!({"timestamp": at.to_string(), "payload": {"rate_limits": {
        "primary": {"used_percent": 37.25, "window_minutes": 10080, "resets_at": at + 3.0 * 86400.0}}}});
    fs::write(rollout, format!("{line}\n")).unwrap();
    fs::write(home.join(".codex/auth.json"), "{}").unwrap();
    // S2.2's post-sign-in refresh is a live read-only provider command. Make
    // its fixture reading available only after the synthetic login completes.
    sb.stub_script("codex", r#"#!/bin/sh
case "$1" in --version) echo 'codex 1.0.0'; exit 0;; esac
while IFS= read -r line; do
  case "$line" in *'"id":2'*)
    echo '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":37.25,"windowDurationMins":10080,"resetsAt":4000000000}}}}';;
  esac
done
"#);
}

fn row(list: &Value, name: &str) -> Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .cloned()
        .unwrap_or(Value::Null)
}

/// Scenario 3, behind the `test-seams` build (it shortens the delay of the one refresh): after
/// the sign-in is done at a "terminal" (stub credentials file), the delayed refresh reads usage
/// into the store once, and `account.list` shows the new sign-in state. Nothing polls.
#[cfg(feature = "test-seams")]
#[test]
fn s3_a_delayed_refresh_reads_usage_and_the_list_shows_the_new_sign_in() {
    let mut sb = off("");
    sb.set_env("PACER_TEST_SIGNIN_REFRESH_MS", "400");
    let service = sb.serve();
    let before = ok(&sb, &service, "account.list", json!({}));
    assert_eq!(row(&before, "codex")["signedIn"], false, "{before}");
    assert!(
        row(&before, "codex")["signin_command"]
            .as_str()
            .unwrap()
            .contains("codex login")
    );
    let seen = usage_entries(&sb).len();
    ok(&sb, &service, "account.signin", json!({"name": "codex"}));
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        - 60.0;
    write_login(&sb, at);
    // Only the post-login refresh can have received the fixture reading: nothing
    // here lists or checks usage before observing the ledger.
    let read = sb.wait_until(std::time::Duration::from_secs(20), || {
        usage_entries(&sb).iter().any(|e| e.contains("37.25"))
    });
    assert!(
        read,
        "the delayed refresh never filed the reading in the usage ledger ({seen} entries before)"
    );
    let after = ok(&sb, &service, "account.list", json!({}));
    assert_eq!(row(&after, "codex")["signedIn"], true, "{after}");
    assert!(
        row(&after, "codex").get("signin_command").is_none(),
        "{after}"
    );
    // Exactly one refresh, not a poll.
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(refreshes(&sb), 1, "{:?}", sb.stderr_lines());
    no_core_reach(&sb);
}

/// Without the seam the refresh waits its full delay: a sign-in leaves the usage store alone
/// until then, and the service stays quiet (no poll).
#[cfg(not(feature = "test-seams"))]
#[test]
fn s3_without_the_seam_nothing_reads_usage_before_the_delay() {
    let sb = off("");
    let service = sb.serve();
    ok(&sb, &service, "account.signin", json!({"name": "codex"}));
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        - 60.0;
    write_login(&sb, at);
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(refreshes(&sb), 0, "{:?}", sb.stderr_lines());
    let list = ok(&sb, &service, "account.list", json!({}));
    assert_eq!(row(&list, "codex")["signedIn"], true, "{list}");
}

/// A repeated sign-in replaces the pending refresh (one refresh, not two), and a usage check
/// afterwards is answered by a fresh read rather than a leftover of the refresh.
#[cfg(feature = "test-seams")]
#[test]
fn s3_a_repeated_sign_in_makes_one_refresh_and_leaves_later_checks_fresh() {
    let mut sb = off("");
    sb.set_env("PACER_TEST_SIGNIN_REFRESH_MS", "1500");
    let service = sb.serve();
    ok(&sb, &service, "account.signin", json!({"name": "codex"}));
    ok(&sb, &service, "account.signin", json!({"name": "codex"}));
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        - 60.0;
    write_login(&sb, at);
    assert!(sb.wait_until(std::time::Duration::from_secs(20), || refreshes(&sb) > 0));
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(refreshes(&sb), 1, "{:?}", sb.stderr_lines());
    let job = ok(
        &sb,
        &service,
        "account.usage.check",
        json!({"account": "codex"}),
    );
    let id = job["id"].as_str().unwrap().to_owned();
    let mut last = Value::Null;
    let done = sb.wait_until(std::time::Duration::from_secs(30), || {
        last = ok(&sb, &service, "job.get", json!({"id": id}));
        last["state"] != "running"
    });
    assert!(done && last["state"] == "passed", "{last}");
    no_core_reach(&sb);
}
