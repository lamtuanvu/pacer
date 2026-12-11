//! S6.A2 scenarios: the assistant's read tools, their redaction and the `pag_` grant that bounds them, with
//! `PACER_CORE=off`.
//!
//! Every scenario runs in a temporary `HOME` and `PACER_HOME`, with recording stubs for `launchctl`,
//! `systemctl`, `security` (the Keychain), `claude` and `codex` ahead of everything on `PATH`, so no real
//! service manager, Keychain or agent CLI is ever reached. The scenarios that drive a live turn's tools need the
//! `test-seams` build: it opens one turn at start-up in place of the turn engine (S6.A3).
use pacer_acceptance::{Opts, Sandbox};
use pacer_store::{TaskStore, assistant::grants};
#[cfg(feature = "test-seams")]
use serde_json::Value;
use serde_json::json;
use std::fs;

const ENV_KEY: &str = "envkey-Zq8vT3mW9xLp2RkY";
const FILE_KEY: &str = "filekey-Hn4sJ7cB1vQe6TzU";
const KEYCHAIN_KEY: &str = "kckey-Wb5mR8tF2yKd9PxL";

fn strategy() -> String {
    let ep = |name: &str, key: &str| {
        format!(
            "  {name}: {{kind: endpoint, usage: unmetered, connection: {{api: openai-compatible, base_url: \"http://127.0.0.1:1/v1\", key: \"{key}\", models: [{{id: m1, context: 1000, output: 100, tools: true}}]}}}}\n"
        )
    };
    format!(
        "planner: claude-code\naccounts:\n  claude: {{kind: claude}}\n  codex: {{kind: codex}}\n{}{}{}runners:\n  codex: {{}}\nrouting:\n  - default: [codex]\n",
        ep("ep-env", "env:EP_KEY"),
        ep("ep-file", "file"),
        ep("ep-kc", "keychain"),
    )
}

fn log(sb: &Sandbox, name: &str) -> std::path::PathBuf {
    sb.scratch("calls").join(format!("{name}.log"))
}

fn sandbox() -> Sandbox {
    let mut sb = Sandbox::new(Opts {
        strategy_yaml: Some(strategy()),
        ..Opts::core_off()
    });
    sb.set_env("PACER_LOGIN_ENV", "off");
    sb.set_env("EP_KEY", ENV_KEY);
    for tool in ["launchctl", "systemctl", "claude", "codex"] {
        let log = log(&sb, tool);
        sb.stub_script(
            tool,
            &format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit 0\n", log.display()),
        );
    }
    // The Keychain: only pacer's own item for `ep-kc` answers.
    let keychain = log(&sb, "security");
    sb.stub_script(
        "security",
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nif [ \"$5\" = endpoint/ep-kc ]; then echo '{KEYCHAIN_KEY}'; exit 0; fi\nexit 44\n",
            keychain.display()
        ),
    );
    let secrets = sb.pacer_home().join("secrets");
    fs::create_dir_all(&secrets).unwrap_or_else(|e| panic!("{e}"));
    fs::write(secrets.join("ep-file.key"), FILE_KEY).unwrap_or_else(|e| panic!("{e}"));
    sb
}

fn untouched(sb: &Sandbox) {
    for tool in ["launchctl", "systemctl"] {
        let log = log(sb, tool);
        assert!(
            !log.exists(),
            "{tool} was reached: {}",
            fs::read_to_string(&log).unwrap_or_default()
        );
    }
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn issue(sb: &Sandbox, turn: &str) -> String {
    let mut store = TaskStore::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
    let db = store.connection().unwrap_or_else(|e| panic!("{e}"));
    grants::issue(db, turn, "conv-1", now() + 3600.0, now()).unwrap_or_else(|e| panic!("{e}"))
}

fn revoke(sb: &Sandbox, turn: &str) {
    let mut store = TaskStore::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
    let db = store.connection().unwrap_or_else(|e| panic!("{e}"));
    grants::revoke(db, turn).unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn an_assistant_grant_reaches_no_operation_but_assistant_tool() {
    let sb = sandbox();
    let grant = issue(&sb, "turn-1");
    let service = sb.serve();
    for op in [
        "assistant.status",
        "task.list",
        "task.get",
        "dispatch.submit",
        "snapshot.get",
        "assistant.ask",
        "settings.get",
    ] {
        let reply = sb.http_with_token(&service, &grant, op, json!({"turnId": "turn-1"}));
        assert_eq!(reply.status, 403, "{op}: {}", reply.body);
    }
    drop(service);
    untouched(&sb);
}

#[test]
fn assistant_tool_refuses_a_dead_or_foreign_grant_and_a_turn_that_is_not_open() {
    let sb = sandbox();
    let live = issue(&sb, "turn-1");
    let revoked = issue(&sb, "turn-2");
    revoke(&sb, "turn-2");
    let service = sb.serve();
    let call = |token: &str, turn: &str| {
        sb.http_with_token(
            &service,
            token,
            "assistant.tool",
            json!({"turnId": turn, "name": "budget", "params": {}}),
        )
    };
    // Dead or unknown: the door answers as for any expired grant.
    for token in [
        revoked.as_str(),
        &format!("pag_{}", "0".repeat(64)),
        "pag_short",
    ] {
        let reply = call(token, "turn-2");
        assert!(
            matches!(reply.status, 401 | 403),
            "{}: {}",
            reply.status,
            reply.body
        );
    }
    let foreign = call(&live, "turn-2");
    assert_eq!(foreign.status, 403, "{}", foreign.body);
    assert_eq!(
        foreign.json()["error"]["message"],
        "This assistant grant belongs to another turn."
    );
    let closed = call(&live, "turn-1");
    assert_eq!(closed.status, 403, "{}", closed.body);
    assert_eq!(
        closed.json()["error"]["message"],
        "That assistant turn has ended; its tools are closed."
    );
    // The operator's own token cannot run a turn's tools either.
    let operator = sb.http(
        &service,
        "assistant.tool",
        json!({"turnId": "turn-1", "name": "budget"}),
    );
    assert_ne!(operator.status, 200, "{}", operator.body);
    drop(service);
    untouched(&sb);
}

#[cfg(feature = "test-seams")]
mod live_turn {
    use super::*;
    use std::time::Duration;

    const TURN: &str = "turn-seam";

    fn task(sb: &Sandbox, n: usize, title: &str) -> String {
        let id = format!("t-20261211-100000-{n:04x}");
        let created = now() - 600.0;
        let record = json!({
            "id": id, "rev": 3, "state": "running", "createdAt": created, "title": title,
            "brief": {"repo": sb.repo(), "goal": format!("secret goal text {ENV_KEY}"), "title": title},
            "attempts": [], "executor": "codex",
        });
        let mut store = TaskStore::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
        store
            .insert(&record, now())
            .unwrap_or_else(|e| panic!("{e}"));
        id
    }

    struct Turn {
        sb: Sandbox,
        service: Option<pacer_acceptance::Service>,
        grant: String,
    }

    impl Turn {
        fn start(mut sb: Sandbox, max_rounds: u32) -> Self {
            sb.set_env(
                "PACER_TEST_ASSISTANT_TURN",
                &json!({"turnId": TURN, "conversationId": "conv-1", "scope": {"kind": "dispatch", "days": 7}, "maxRounds": max_rounds}).to_string(),
            );
            let service = sb.serve();
            let file = sb.pacer_home().join(".test-assistant-grant");
            assert!(
                sb.wait_until(Duration::from_secs(10), || file.exists()),
                "the seam opened no turn"
            );
            let grant = fs::read_to_string(&file).unwrap_or_else(|e| panic!("{e}"));
            Self {
                sb,
                service: Some(service),
                grant,
            }
        }

        fn call(&self, name: &str, params: Value) -> pacer_acceptance::HttpReply {
            let service = self.service.as_ref().unwrap_or_else(|| panic!("stopped"));
            self.sb.http_with_token(
                service,
                &self.grant,
                "assistant.tool",
                json!({"turnId": TURN, "name": name, "params": params}),
            )
        }

        fn end(&self) -> Value {
            fs::write(self.sb.pacer_home().join(".test-assistant-turn-end"), "")
                .unwrap_or_else(|e| panic!("{e}"));
            let report = self.sb.pacer_home().join(".test-assistant-turn-cards.json");
            assert!(
                self.sb
                    .wait_until(Duration::from_secs(10), || report.exists()),
                "the turn did not end"
            );
            serde_json::from_str(&fs::read_to_string(&report).unwrap_or_else(|e| panic!("{e}")))
                .unwrap_or_else(|e| panic!("{e}"))
        }
    }

    impl Drop for Turn {
        fn drop(&mut self) {
            drop(self.service.take());
        }
    }

    fn content(reply: &pacer_acceptance::HttpReply) -> String {
        assert_eq!(reply.status, 200, "{}", reply.body);
        let value = reply.json();
        value["result"]["content"]
            .as_str()
            .unwrap_or_else(|| panic!("{value}"))
            .to_owned()
    }

    #[test]
    fn keys_and_the_home_path_never_reach_the_model_and_no_usage_refresh_starts() {
        let sb = sandbox();
        let home = sb.home().display().to_string();
        let title = format!("deploy {ENV_KEY} {FILE_KEY} {KEYCHAIN_KEY} from {home}/work");
        let id = task(&sb, 1, &title);
        let turn = Turn::start(sb, 8);
        let token = fs::read_to_string(turn.sb.pacer_home().join("token")).unwrap_or_default();
        let mut seen = String::new();
        for (name, params) in [
            ("task_get", json!({"id": id})),
            ("task_events", json!({"id": id})),
            ("tasks_list", json!({})),
            ("budget", json!({})),
            ("activity", json!({})),
            ("strategies", json!({})),
        ] {
            seen.push_str(&turn.call(name, params).body);
        }
        for secret in [
            ENV_KEY,
            FILE_KEY,
            KEYCHAIN_KEY,
            home.as_str(),
            "secret goal text",
        ] {
            assert!(!seen.contains(secret), "{secret} reached the model: {seen}");
        }
        assert!(
            token.trim().is_empty() || !seen.contains(token.trim()),
            "the service token reached the model"
        );
        // The title is shown, with every key and the home path replaced. (The sandbox's temporary home has a
        // key-shaped segment, so the pattern pass redacts it before the home becomes `~`, as in TypeScript.)
        let got = content(&turn.call("task_get", json!({"id": id})));
        assert!(
            got.contains("\"title\":\"deploy [redacted] [redacted] [redacted] from "),
            "{got}"
        );
        assert!(!got.contains(&home) && !got.contains("goal"), "{got}");
        assert!(!seen.contains("\"goal\""), "{seen}");
        // A read with a configured Keychain key asks the stubbed `security` only, for pacer's own item.
        let keychain = fs::read_to_string(log(&turn.sb, "security")).unwrap_or_default();
        assert!(
            keychain
                .lines()
                .all(|l| l.starts_with("find-generic-password -s pacer -a endpoint/")),
            "{keychain}"
        );
        // No read started a live usage refresh: no agent CLI ran.
        for cli in ["claude", "codex"] {
            let log = log(&turn.sb, cli);
            assert!(
                !log.exists(),
                "{cli} ran: {}",
                fs::read_to_string(&log).unwrap_or_default()
            );
        }
        turn.end();
        untouched(&turn.sb);
    }

    #[test]
    fn the_budget_refuses_the_next_call_and_an_ended_turn_refuses_every_call() {
        let turn = Turn::start(sandbox(), 2);
        assert_eq!(turn.call("budget", json!({})).status, 200);
        assert_eq!(turn.call("strategies", json!({})).status, 200);
        let spent = turn.call("budget", json!({}));
        assert_eq!(spent.status, 403, "{}", spent.body);
        assert_eq!(
            spent.json()["error"]["message"],
            "That turn has used its tool-call budget."
        );
        let report = turn.end();
        assert_eq!(report["used"], 2);
        let ended = turn.call("budget", json!({}));
        assert!(
            matches!(ended.status, 401 | 403),
            "{}: {}",
            ended.status,
            ended.body
        );
        untouched(&turn.sb);
    }

    #[test]
    fn a_proposal_outside_the_list_or_with_a_request_id_is_dropped_and_a_valid_one_is_a_card() {
        let sb = sandbox();
        let id = task(&sb, 2, "stop me");
        let turn = Turn::start(sb, 8);
        let outside = turn.call(
            "propose_action",
            json!({"op": "task.delete", "params": {"id": id}}),
        );
        assert_eq!(outside.json()["result"]["ok"], false, "{}", outside.body);
        let request_id = turn.call(
            "propose_action",
            json!({"op": "task.stop", "params": {"id": id, "requestId": "r-1"}}),
        );
        assert_eq!(
            request_id.json()["result"]["ok"],
            false,
            "{}",
            request_id.body
        );
        let valid = turn.call(
            "propose_action",
            json!({"op": "task.stop", "params": {"id": id}, "why": "it is stuck"}),
        );
        assert_eq!(valid.json()["result"]["ok"], true, "{}", valid.body);
        let report = turn.end();
        let cards = report["cards"]
            .as_array()
            .unwrap_or_else(|| panic!("{report}"));
        assert_eq!(cards.len(), 1, "{report}");
        assert_eq!(cards[0]["op"], "task.stop");
        assert_eq!(cards[0]["params"], json!({"id": id, "expect_rev": 3}));
        assert_eq!(
            report["notes"].as_array().map(Vec::len),
            Some(2),
            "{report}"
        );
        // Nothing ran: the task is still running at the same revision.
        let mut store = TaskStore::open(turn.sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
        let record = store
            .read(&id)
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("no task"));
        assert_eq!(record["state"], "running", "{record}");
        untouched(&turn.sb);
    }

    #[test]
    fn a_result_over_the_cap_is_cut_on_a_character_boundary_and_marked() {
        let sb = sandbox();
        for n in 0..120 {
            task(&sb, 100 + n, &"é".repeat(90));
        }
        let turn = Turn::start(sb, 8);
        let text = content(&turn.call("tasks_list", json!({"limit": 100})));
        assert!(text.len() <= 32 * 1024 + 64, "{}", text.len());
        let inner = text
            .strip_prefix("<data tool=\"tasks_list\">\n")
            .and_then(|t| t.strip_suffix("\n</data>"))
            .unwrap_or_else(|| panic!("{text}"));
        let value: Value = serde_json::from_str(inner).unwrap_or_else(|e| panic!("{e}: {inner}"));
        assert_eq!(value["truncated"], true);
        assert_eq!(
            value["note"],
            "The result was larger than 32 KiB and was cut."
        );
        turn.end();
        untouched(&turn.sb);
    }
}
