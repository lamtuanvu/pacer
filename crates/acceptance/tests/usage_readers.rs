#![allow(clippy::unwrap_used)]
//! S2.2 scenarios: the usage readers that run a provider command (Codex live, the Ark CLI plan,
//! metered `opencode stats`), answered natively with the core off. Every provider command is a
//! stub on the sandbox `PATH`; the sandbox `HOME` and `PACER_HOME` are temporary.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, time::Duration};

fn sandbox(strategy: &str) -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    sb
}

fn status(sb: &Sandbox, service: &Service) -> Value {
    let reply = sb.http(service, "routing.status", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"].clone()
}

fn row(status: &Value, id: &str) -> Value {
    status["providers"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == id))
        .cloned()
        .unwrap_or(Value::Null)
}

const CODEX: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

/// S2.2-1: the usage loop refreshes Codex through `codex app-server`; the account shows both
/// windows.
#[test]
fn s2_2_1_codex_live_windows_reach_status() {
    let sb = sandbox(CODEX);
    let record = sb.scratch("rec").join("codex.args");
    sb.stub_script(
        "codex",
        &format!(
            "echo \"$@|$CODEX_HOME\" > {rec}\nwhile IFS= read -r line; do\n case \"$line\" in *'\"id\":2'*) echo '{{\"id\":2,\"result\":{{\"rateLimits\":{{\"primary\":{{\"usedPercent\":42,\"windowDurationMins\":300,\"resetsAt\":4000000000}},\"secondary\":{{\"usedPercent\":10,\"windowDurationMins\":10080,\"resetsAt\":4000600000}}}}}}}}';; esac\ndone",
            rec = record.display()
        ),
    );
    let service = sb.serve();
    let found = sb.wait_until(Duration::from_secs(90), || {
        let codex = row(&status(&sb, &service), "codex");
        codex["windows"].to_string().contains("\"5h\"")
    });
    let codex = row(&status(&sb, &service), "codex");
    assert!(found, "no live windows: {codex}");
    let names: Vec<&str> = codex["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"5h") && names.contains(&"weekly"),
        "{codex}"
    );
    let args = fs::read_to_string(&record).unwrap();
    assert!(
        args.starts_with("-s read-only -a never app-server|"),
        "{args}"
    );
    assert!(
        args.contains(".codex"),
        "CODEX_HOME is the account folder: {args}"
    );
}

/// S2.2-2: a Codex stub that never answers is stopped at the timeout; the account keeps a
/// reading with the reason and no child is left behind.
#[test]
fn s2_2_2_a_silent_codex_times_out_and_leaves_no_child() {
    let sb = sandbox(CODEX);
    let pids = sb.scratch("rec").join("pids");
    sb.stub_script(
        "codex",
        &format!("sleep 120 &\necho $$ $! > {}\nwait", pids.display()),
    );
    let service = sb.serve();
    assert!(
        sb.wait_until(Duration::from_secs(60), || pids.exists()),
        "the usage loop never ran the stub"
    );
    let pids_text = fs::read_to_string(&pids).unwrap();
    let gone = sb.wait_until(Duration::from_secs(60), || {
        pids_text.split_whitespace().all(|pid| {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| !s.success())
        })
    });
    assert!(gone, "children still alive: {pids_text}");
    // The service stays up and answers.
    assert!(status(&sb, &service)["providers"].is_array());
}

const ARK: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  byteplus: {kind: endpoint, usage: quota, quota_source: arkcli, model: coding-plan/m}\nrunners:\n  opencode#byteplus: {}\nrouting:\n  - default: [opencode#byteplus]\n";

/// S2.2-3: an Ark CLI that reports an expired login gives `unknown / authentication_failed`.
#[test]
fn s2_2_3_an_expired_ark_login_asks_for_sign_in() {
    let sb = sandbox(ARK);
    sb.stub_script(
        "arkcli",
        "echo '{\"items\":[{\"product\":\"coding-plan\",\"error\":\"sso sts: refresh_token expired\"}]}'",
    );
    sb.stub_script("opencode", "exit 0");
    let service = sb.serve();
    let found = sb.wait_until(Duration::from_secs(90), || {
        status(&sb, &service)
            .to_string()
            .contains("arkcli auth login")
    });
    let all = status(&sb, &service);
    assert!(found, "no sign-in message: {all}");
}

const METERED: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  acme:\n    kind: endpoint\n    source: opencode\n    provider: acme\n    usage: metered\n    model: acme/big\n    budget: {weekly_usd: 10}\nrunners:\n  opencode#acme: {}\nrouting:\n  - default: [opencode#acme]\n";

/// S2.2-4: metered spend from `opencode stats` appears as a `7d $` window.
#[test]
fn s2_2_4_metered_spend_is_a_dollar_window() {
    let sb = sandbox(METERED);
    sb.stub_script(
        "opencode",
        "case \"$1\" in stats) echo '{\"models\":[{\"model\":{\"providerID\":\"acme\",\"id\":\"big\"},\"tokens\":{\"input\":10,\"output\":5},\"cost\":3}]}';; esac",
    );
    let service = sb.serve();
    let found = sb.wait_until(Duration::from_secs(90), || {
        status(&sb, &service).to_string().contains("7d $")
    });
    let all = status(&sb, &service);
    assert!(found, "no dollar window: {all}");
}
