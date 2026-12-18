#![allow(clippy::unwrap_used)]
//! M3 A2 scenarios: `account.usage.check` of a Claude account with `usage: quota` runs the small
//! Claude Code task through the native runner (S1-X6), core off. The agent is a stub on the
//! sandbox `PATH`; a real Claude run is UNVERIFIED.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

const GOOD: &str = r#"#!/bin/sh
case "$1" in --version) echo '2.1.400 (Claude Code)'; exit 0;; esac
{ printf 'cwd=%s\n' "$PWD"; env | sort; printf 'ARGV\n'; for a in "$@"; do printf '%s\n' "$a"; done; } > "$HOME/probe-seen.txt"
echo '{"type":"system","subtype":"init"}'
echo '{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"seven_day":{"utilization":0.42,"resetsAt":4000000000},"five_hour":{"utilization":0.1,"resetsAt":3999990000}}}}'
echo '{"type":"result","subtype":"success","result":"OK"}'
"#;

fn setup(claude: Option<&str>) -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("ANTHROPIC_API_KEY", "sk-must-not-reach-the-probe");
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    fs::create_dir_all(sb.home().join(".claude")).unwrap();
    if let Some(script) = claude {
        sb.stub_script("claude", script);
    }
    sb
}

fn run_check(sb: &Sandbox, service: &Service, secs: u64) -> Value {
    let reply = sb.http(
        service,
        "account.usage.check",
        json!({"account": "claude", "consent": true}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let id = reply.json()["result"]["id"].as_str().unwrap().to_owned();
    let mut last = Value::Null;
    let done = sb.wait_until(Duration::from_secs(secs), || {
        last = sb.http(service, "job.get", json!({"id": id})).json()["result"].clone();
        last["state"] != "running"
    });
    assert!(done, "job {id} never settled: {last}");
    last
}

fn scratch_is_empty(sb: &Sandbox) {
    let dir = sb.pacer_home().join("scratch");
    let left = fs::read_dir(dir).map_or(0, Iterator::count);
    assert_eq!(left, 0, "the probe left its scratch directory behind");
}

/// A fresh observation from the stream passes the job, the reading is stored, and the agent ran
/// with the TypeScript probe's arguments and a stripped environment.
#[test]
fn a_probe_that_observes_new_usage_passes() {
    let sb = setup(Some(GOOD));
    let service = sb.serve();
    let done = run_check(&sb, &service, 30);
    assert_eq!(done["state"], "passed", "{done}");
    assert_eq!(
        done["steps"][0]["detail"],
        "New usage observation received."
    );
    let seen = fs::read_to_string(sb.home().join("probe-seen.txt")).unwrap();
    let (env, argv) = seen.split_once("ARGV\n").unwrap();
    assert!(!env.contains("sk-must-not-reach-the-probe"), "{env}");
    assert!(!env.contains("ANTHROPIC_API_KEY"), "{env}");
    assert!(env.contains("PACER_ROLE=executor"), "{env}");
    assert!(
        env.contains(&format!("HOME={}", sb.home().display())),
        "{env}"
    );
    // Claude's own default folder stays implicit.
    assert!(!env.contains("CLAUDE_CONFIG_DIR"), "{env}");
    assert!(env.contains("/scratch/usage-"), "{env}");
    assert_eq!(
        argv.lines().collect::<Vec<_>>(),
        [
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--max-turns",
            "1",
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--setting-sources",
            "",
            "--no-session-persistence",
            "Reply with OK only."
        ]
    );
    // The probe files its reading in the usage ledger under the account's login (ADR 0035).
    let filed: Vec<Value> = fs::read_dir(sb.pacer_home().join("usage/claude"))
        .unwrap()
        .map(|e| serde_json::from_slice(&fs::read(e.unwrap().path()).unwrap()).unwrap())
        .collect();
    assert_eq!(filed.len(), 1, "{filed:?}");
    assert_eq!(filed[0]["source"], "session-log", "{filed:?}");
    assert_eq!(filed[0]["windows"][0]["name"], "weekly", "{filed:?}");
    assert_eq!(filed[0]["windows"][0]["usedPct"], 42.0, "{filed:?}");
    scratch_is_empty(&sb);
}

/// A quota-exceeded or signed-out agent exits non-zero: the job fails with the fixed text and the
/// agent's own output never reaches the record.
#[test]
fn a_quota_exceeded_exit_fails_the_job() {
    let sb = setup(Some(
        "#!/bin/sh\necho 'Claude usage limit reached sk-must-not-reach-the-probe' >&2\nexit 1\n",
    ));
    let service = sb.serve();
    let done = run_check(&sb, &service, 30);
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(
        done["error"]["message"],
        "Claude Code usage check failed. Check this account\u{2019}s sign-in and subscription, then try again."
    );
    assert_eq!(done["steps"][0]["state"], "failed");
    assert!(!done.to_string().contains("sk-must-not"), "{done}");
    scratch_is_empty(&sb);
}

/// A clean exit whose stream carries no usable rate-limit event is not a new observation.
#[test]
fn a_stream_without_a_rate_limit_event_is_no_new_observation() {
    let sb = setup(Some(
        "#!/bin/sh\necho '{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"OK\"}'\n",
    ));
    let service = sb.serve();
    let done = run_check(&sb, &service, 30);
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(
        done["error"]["message"],
        "No new usage observation from Claude Code. The previous reading is unchanged. Update Claude Code and check this account\u{2019}s subscription."
    );
    scratch_is_empty(&sb);
}

/// With no `claude` on the `PATH` the job fails with the install text and starts nothing.
#[test]
fn a_missing_agent_fails_the_job() {
    let sb = setup(None);
    let service = sb.serve();
    let done = run_check(&sb, &service, 30);
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(
        done["error"]["message"],
        "Claude Code is not installed. Install it and sign in to this account."
    );
}

/// A default account whose folder is gone is not read through another native login.
#[test]
fn a_missing_account_folder_fails_the_job() {
    let sb = setup(Some(GOOD));
    fs::remove_dir_all(sb.home().join(".claude")).unwrap();
    let service = sb.serve();
    let done = run_check(&sb, &service, 30);
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(
        done["error"]["message"],
        "Account folder unavailable. Reconnect this account and try again."
    );
    assert!(!sb.home().join("probe-seen.txt").exists());
}

/// The probe is bounded at 60 seconds: a hung agent is killed and the job fails.
#[test]
fn a_hung_agent_is_cut_off_at_the_timeout() {
    let sb = setup(Some("#!/bin/sh\nexec sleep 300\n"));
    let service = sb.serve();
    let started = std::time::Instant::now();
    let done = run_check(&sb, &service, 100);
    assert_eq!(done["state"], "failed", "{done}");
    assert!(
        done["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Claude Code usage check failed."),
        "{done}"
    );
    assert!(started.elapsed() >= Duration::from_secs(55));
    scratch_is_empty(&sb);
}
