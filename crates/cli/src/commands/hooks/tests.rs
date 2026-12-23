#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn ctx() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().join("home"),
        dir.path().join("pacer"),
        Default::default(),
        1800000000.0,
    );
    std::fs::create_dir_all(&ctx.home).unwrap();
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    (dir, ctx)
}
fn oracle(ctx: &Ctx, arg: Value) -> String {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands/hooks/tests/oracle.ts");
    let bun = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("bun"))
        .find(|p| p.is_file())
        .unwrap();
    let mut child = Command::new(bun)
        .arg(script)
        .env_clear()
        .env("HOME", &ctx.home)
        .env("PACER_HOME", &ctx.pacer_home)
        .env("PACER_LOGIN_ENV", "off")
        .env("TZ", "UTC")
        .env("PATH", std::env::var_os("PATH").unwrap())
        .envs(&ctx.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(arg.to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim_end().into()
}
/// The oracle and the recorded texts are in UTC. The process reads its zone once, so a test that
/// compares times runs itself again in a child with `TZ=UTC`; true in the parent, which is done.
pub(super) fn ran_in_utc(test: &str) -> bool {
    if std::env::var_os("PACER_TEST_UTC_CHILD").is_some() {
        return false;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("commands::hooks::{test}")])
        .env("PACER_TEST_UTC_CHILD", "1")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    // A renamed test must not pass by running nothing.
    assert!(text.contains("1 passed"), "{text}");
    true
}
#[test]
fn cold_and_invalid_activity_profiles_match_typescript() {
    if ran_in_utc("tests::cold_and_invalid_activity_profiles_match_typescript") {
        return;
    }
    let (_dir, ctx) = ctx();
    std::fs::write(ctx.pacer_home.join("strategy.yaml"), "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n").unwrap();
    let logs = ctx.home.join(".claude/projects/fixture");
    std::fs::create_dir_all(&logs).unwrap();
    let mut log = String::new();
    for day in 0..20 {
        let timestamp = (ctx.now - f64::from(day) * 86400.0).to_string();
        log.push_str(&format!("{}\n", json!({"timestamp":timestamp})));
    }
    std::fs::write(logs.join("session.jsonl"), log).unwrap();
    std::fs::File::open(logs.join("session.jsonl"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(ctx.now))
        .unwrap();
    for cached in [None, Some(json!({"bins":[],"active":false}))] {
        let path = ctx.pacer_home.join("activity.json");
        let _ = std::fs::remove_file(&path);
        if let Some(value) = &cached {
            std::fs::write(&path, value.to_string()).unwrap();
        }
        let status = status::status(&ctx, None).unwrap();
        let native: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let _ = std::fs::remove_file(&path);
        if let Some(value) = &cached {
            std::fs::write(&path, value.to_string()).unwrap();
        }
        let ts: Value =
            serde_json::from_str(&oracle(&ctx, json!({"op":"activity", "now":ctx.now}))).unwrap();
        assert_eq!(native, ts);
        assert_eq!(status["calendarPace"], false);
    }
}
#[test]
fn full_healthy_statusline_matches_typescript() {
    if ran_in_utc("tests::full_healthy_statusline_matches_typescript") {
        return;
    }
    let (_dir, mut ctx) = ctx();
    std::fs::write(ctx.pacer_home.join("strategy.yaml"), "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  work: {kind: claude, home: ~/work-claude}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n").unwrap();
    for (folder, percent, age, mode) in [
        (None, 37, 7200.0, "normal"),
        (Some("work-claude"), 81, 0.0, "strict"),
        (Some("unknown"), 95, 0.0, "emergency"),
        (None, 100, 0.0, "emergency"),
    ] {
        // Each capture is newer than the last; the ledger keeps the newest capture of a folder.
        ctx.now += 60.0;
        let strategy_path = ctx.pacer_home.join("strategy.yaml");
        let strategy = std::fs::read_to_string(&strategy_path)
            .unwrap()
            .split("plugins:")
            .next()
            .unwrap()
            .to_owned();
        std::fs::write(
            &strategy_path,
            format!(
                "{strategy}plugins:\n  policy: {{mode: {}}}\n",
                if percent == 95 { "closed" } else { "open" }
            ),
        )
        .unwrap();
        ctx.env.remove("CLAUDE_CONFIG_DIR");
        if let Some(folder) = folder {
            ctx.env.insert(
                "CLAUDE_CONFIG_DIR".into(),
                ctx.home.join(folder).to_string_lossy().into(),
            );
        }
        std::fs::create_dir_all(ctx.pacer_home.join("state")).unwrap();
        std::fs::write(
            ctx.pacer_home.join("state/mode-hold.json"),
            json!({"mode":mode,"until":ctx.now+600.0}).to_string(),
        )
        .unwrap();
        let input = json!({"rate_limits":{"seven_day":{"used_percentage":percent,"resets_at":ctx.now+259200.0}}}).to_string();
        let native = status::statusline(&ctx, &input);
        let ts = oracle(&ctx, json!({"op":"statusline","now":ctx.now,"input":input}));
        assert!(!native.is_empty());
        assert_eq!(native, ts, "{folder:?}");
        if folder == Some("unknown") {
            // A folder no account shares files its own reading; the line shows the planner's (37%).
            assert!(native.contains("37%"), "{native}");
        } else if percent < 100 {
            assert!(native.contains(&format!("{percent}%")), "{native}");
        } else {
            assert!(native.contains("out · back"), "{native}");
        }
        assert!(native.contains("policy:"), "{native}");
        if percent == 95 {
            assert!(native.contains("policy: closed"), "{native}");
        }
        // The ledger keeps the reading, so a later line ages it without recapturing.
        let mut later = ctx.clone();
        later.now += age;
        let native = status::statusline(&later, "{}");
        let ts = oracle(&later, json!({"op":"statusline","now":later.now}));
        assert_eq!(native, ts);
        // Nothing stores "stale": the ledger's reading is shown for as long as it is still in force.
        assert!(!native.contains("stale reading"), "{native}");
    }
}

fn denying_status() -> Value {
    json!({"planner":"claude-code", "mode":"strict", "providers":[{"id":"claude-code","verdict":"AHEAD"}],"executors":{"ranked":[{"id":"codex","eligibility":{"state":"eligible"}}]}})
}
#[test]
fn cursor_nonobjects_fail_open_under_denying_budget() {
    let (_dir, ctx) = ctx();
    std::fs::write(ctx.pacer_home.join("strategy.yaml"), "planner: cursor\naccounts:\n  cursor: {kind: cursor}\nrunners:\n  cursor: {}\nrouting:\n  - default: [cursor]\n").unwrap();
    let adapters = pacer_routing::classify::Adapters::new();
    assert!(
        guard::run_with(&ctx, "cursor", "{}", &adapters, || Ok(denying_status())).contains("deny")
    );
    for input in ["null", "42", "\"text\"", "[]"] {
        assert_eq!(
            guard::run_with(&ctx, "cursor", input, &adapters, || Ok(denying_status())),
            "{\"permission\":\"allow\"}"
        );
    }
}
#[test]
fn configured_classifier_exemption_precedes_budget_denial() {
    use pacer_routing::classify::*;
    struct Nonexecution;
    impl Classifier for Nonexecution {
        fn id(&self) -> &str {
            "ollama"
        }
        fn external(&self) -> bool {
            false
        }
        fn ask(&self, _: &Value, _: Decision, _: std::time::Duration) -> Result<Answer, String> {
            Ok(Answer {
                value: json!(false),
                confidence: 0.99,
                probabilities: None,
                latency_ms: 0.0,
                cost_usd: 0.0,
            })
        }
    }
    let (_dir, ctx) = ctx();
    std::fs::write(ctx.pacer_home.join("strategy.yaml"), "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\nclassifier:\n  default: ollama\n").unwrap();
    let input = r#"{"tool_name":"Agent","tool_input":{"subagent_type":"general-purpose","prompt":"research design"}}"#;
    assert!(
        guard::run_with(&ctx, "claude-code", input, &Adapters::new(), || Ok(
            denying_status()
        ))
        .contains("deny")
    );
    let mut adapters = Adapters::new();
    adapters.register(Box::new(Nonexecution));
    assert_eq!(
        guard::run_with(&ctx, "claude-code", input, &adapters, || Ok(
            denying_status()
        )),
        ""
    );
    let ts: Value =
        serde_json::from_str(&oracle(&ctx, json!({"op":"classifier", "now":ctx.now}))).unwrap();
    assert_eq!(ts["allow"], true);
    let labels = std::fs::read_to_string(ctx.pacer_home.join("labels.jsonl")).unwrap();
    assert!(labels.contains("\"source\":\"classifier\""));
}
#[test]
fn utf16_guard_event_ids_match_typescript_at_astral_boundaries() {
    let (_dir, ctx) = ctx();
    for text in ["😀".repeat(4001), format!("{}😀", "a".repeat(3999))] {
        let input = json!({"tool_name":"Agent","tool_input":{"subagent_type":"general-purpose","prompt":text}}).to_string();
        guard::run_with(
            &ctx,
            "claude-code",
            &input,
            &pacer_routing::classify::Adapters::new(),
            || Ok(denying_status()),
        );
        let labels = std::fs::read_to_string(ctx.pacer_home.join("labels.jsonl")).unwrap();
        let last: Value = serde_json::from_str(labels.lines().last().unwrap()).unwrap();
        let ts: Value = serde_json::from_str(&oracle(
            &ctx,
            json!({"op":"unicode","text":text,"now":ctx.now}),
        ))
        .unwrap();
        assert_eq!(last["event_id"], ts["id"]);
    }
}

#[test]
fn message_excerpts_keep_400_utf16_units_including_split_surrogate() {
    let (_dir, ctx) = ctx();
    for text in [
        "😀".repeat(400),
        format!("{}😀", "a".repeat(399)),
        format!("{}😀", "\u{fdd0}".repeat(399)),
    ] {
        let rendered =
            messaging::render(&[json!({"body":text,"from":"human","kind":"message","id":"m"})]);
        let excerpt = rendered
            .strip_prefix("- human (message, m): ")
            .unwrap()
            .split('\n')
            .next()
            .unwrap();
        let ts = oracle(&ctx, json!({"op":"unicode","text":text,"now":ctx.now}));
        let ts = pacer_js_json::quoted::parse(ts.as_bytes()).unwrap();
        assert_eq!(excerpt, ts["excerpt"].as_str().unwrap());
        let json = pacer_js_json::quoted::stringify(&json!({"reason":rendered}));
        if text.starts_with('a') {
            assert!(json.contains("\\ud83d"));
        }
    }
}

/// With `pacer-classify` off TypeScript's guard has no opinion: the deny list decides alone and no
/// decision is logged.
#[test]
fn the_guard_asks_no_classifier_while_pacer_classify_is_off() {
    let input = r#"{"tool_name":"Agent","tool_input":{"subagent_type":"general-purpose","prompt":"implement it"}}"#;
    for (plugins, logged) in [
        ("", true),
        ("plugins:\n  disabled: [pacer-classify]\n", false),
    ] {
        let (_dir, ctx) = ctx();
        std::fs::write(ctx.pacer_home.join("strategy.yaml"), format!("planner: claude-code\naccounts:\n  claude: {{kind: claude}}\nrunners:\n  claude-code: {{}}\nrouting:\n  - default: [claude-code]\n{plugins}")).unwrap();
        let answer = guard::run_with(
            &ctx,
            "claude-code",
            input,
            &pacer_routing::classify::Adapters::new(),
            || Ok(denying_status()),
        );
        assert!(answer.contains("deny"), "{plugins}: {answer}");
        assert_eq!(
            ctx.pacer_home.join("decisions.jsonl").exists(),
            logged,
            "{plugins}"
        );
    }
}
