#![allow(clippy::unwrap_used)]
use super::*;
use pacer_foundation::api::OpFuture;
use std::os::unix::fs::PermissionsExt;

const STRATEGY: &str = "accounts:\n  claude: {kind: claude}\n  ep: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: \"http://127.0.0.1:1/v1\", key: none, models: [{id: m1, name: Model One, context: 1000, output: 100, tools: true}, {id: m2, context: 1000, output: 100, tools: false}]}}\n  bare: {kind: endpoint, usage: unmetered}\nplanner: claude-code#claude\nrunners: {\"opencode#ep\": {model: pacer-ep/m2}}\nrouting: [{default: [opencode#ep]}]\n";

fn ctx(dir: &tempfile::TempDir, env: &[(&str, &str)]) -> Ctx {
    Ctx::with(
        dir.path().into(),
        dir.path().into(),
        env.iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
        1_700_000_000.0,
    )
}

fn message(op: &str, params: Value) -> String {
    match parse(op, params) {
        Err(error) => error.message,
        Ok(_) => "ok".into(),
    }
}

#[test]
fn param_issues_match_zod_text_and_order() {
    let set = "assistant.settings.set";
    assert_eq!(
        message(set, json!({})),
        "expect_rev: Invalid input: expected number, received undefined"
    );
    assert_eq!(
        message(
            set,
            json!({"runner":1,"account":true,"expect_rev":1.5,"limits":[],"retention":null})
        ),
        "runner: Invalid input: expected string, received number; account: Invalid input: expected string, received boolean; limits: Invalid input: expected object, received array; retention: Invalid input: expected object, received null; expect_rev: Invalid input: expected int, received number"
    );
    assert_eq!(
        message(
            set,
            json!({"runner":null,"account":null,"expect_rev":-1e300,"limits":{"maxInputTokens":1e300,"maxToolRounds":-1e300}})
        ),
        "limits.maxInputTokens: Too big: expected int to be <=9007199254740991; limits.maxInputTokens: Too big: expected number to be <=200000; limits.maxToolRounds: Too small: expected int to be >=-9007199254740991; limits.maxToolRounds: Too small: expected number to be >=0; expect_rev: Too small: expected int to be >=-9007199254740991; expect_rev: Too small: expected number to be >0"
    );
    assert_eq!(
        message(
            set,
            json!({"runner":"","account":"a".repeat(65),"expect_rev":0})
        ),
        "runner: Too small: expected string to have >=1 characters; account: Too big: expected string to have <=64 characters; expect_rev: Too small: expected number to be >0"
    );
    let Params::Settings(p) = parse(set, json!({"runner":null,"account":null,"expect_rev":1,"limits":{"maxInputTokens":5000,"x":1},"extra":1})).unwrap() else {
        panic!("settings")
    };
    assert_eq!(p.limits, Some(vec![Some(5000), None, None, None, None]));
    assert_eq!(p.retention, None);
    assert_eq!(p.model, None);
    let base = json!({"runner":null,"account":null,"expect_rev":1});
    for (model, parsed) in [(json!(null), None), (json!("m1"), Some("m1".to_owned()))] {
        let mut params = base.clone();
        params["model"] = model;
        let Params::Settings(p) = parse(set, params).unwrap() else {
            panic!("settings")
        };
        assert_eq!(p.model, Some(parsed));
    }
    let mut bad = base.clone();
    bad["model"] = json!("");
    assert_eq!(
        message(set, bad.clone()),
        "model: Too small: expected string to have >=1 characters"
    );
    bad["model"] = json!(5);
    assert_eq!(
        message(set, bad),
        "model: Invalid input: expected string, received number"
    );
    assert_eq!(
        message("assistant.settings.get", json!([])),
        "params: Invalid input: expected object, received array"
    );
    assert_eq!(message("assistant.settings.get", Value::Null), "ok");
    assert_eq!(
        message("assistant.conversations", json!({"before":"x","limit":0})),
        "before: Invalid input: expected number, received string; limit: Too small: expected number to be >=1"
    );
    assert_eq!(
        message("assistant.conversations", json!({"before":1e300})),
        "ok"
    );
    assert_eq!(
        message("assistant.turn", json!({"turnId":"\u{1F600}".repeat(129)})),
        "turnId: Too big: expected string to have <=128 characters"
    );
    assert_eq!(
        message("assistant.turn", json!({"turnId":"\u{1F600}".repeat(128)})),
        "ok"
    );
    assert_eq!(
        message("assistant.delete", json!({"id":null})),
        "id: Invalid input: expected string, received null"
    );
    assert_eq!(
        message("assistant.card.record", json!({})),
        "turnId: Invalid input: expected string, received undefined; cardId: Invalid input: expected string, received undefined; state: Invalid option: expected one of \"done\"|\"failed\"|\"dismissed\"|\"stale\""
    );
    assert_eq!(
        message(
            "assistant.card.record",
            json!({"turnId":"t","cardId":"c","state":"done","result":""})
        ),
        "ok"
    );
    // `backend: z.enum(["pacer","executor"]).optional()`: absent is fine, anything else is one issue, last.
    assert_eq!(
        message(
            set,
            json!({"runner":null,"account":null,"expect_rev":1,"backend":"executor"})
        ),
        "ok"
    );
    for backend in [json!("x"), json!(5), json!(null)] {
        assert_eq!(
            message(
                set,
                json!({"runner":null,"account":null,"expect_rev":1,"backend":backend})
            ),
            "backend: Invalid option: expected one of \"pacer\"|\"executor\""
        );
    }
}

#[test]
fn endpoint_for_follows_the_model_chain_and_the_backend() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("strategy.yaml"), STRATEGY).unwrap();
    let c = ctx(&dir, &[]);
    let strategy = strategy::load(&c).unwrap();
    let place = |account: &str, backend: &str, runner: Option<&str>, model: Option<&str>| Place {
        account: Some(account.into()),
        backend: backend.into(),
        runner: runner.map(Into::into),
        model: model.map(Into::into),
    };
    let ok = |p: Place| strategy::endpoint_for(&c, &strategy, &p).is_some();
    assert!(ok(place("ep", "pacer", None, None)));
    assert!(ok(place("ep", "pacer", Some("opencode#ep"), None)));
    // No model anywhere on the chain: the connection lists none, the account names none, no runner has one.
    assert!(!ok(place("bare", "pacer", None, None)));
    assert!(!ok(place("claude", "pacer", None, None)));
    assert!(!ok(place("missing", "pacer", None, None)));
    // The executor backend runs an account through its CLI: a claude account qualifies, a missing one does not.
    assert!(ok(place("claude", "executor", None, None)));
    assert!(ok(place("ep", "executor", None, None)));
    assert!(!ok(place("missing", "executor", None, None)));
    // A runner of the account that declares a model supplies one even when the named runner has none.
    assert_eq!(
        strategy::runner_model(&strategy, "ep", Some("nope")),
        Some("pacer-ep/m2")
    );
    assert_eq!(strategy::runner_model(&strategy, "bare", None), None);
    assert!(strategy::array_index("0") && strategy::array_index("42"));
    assert!(!strategy::array_index("01") && !strategy::array_index("4294967295"));
}

#[test]
fn accounts_list_in_javascript_key_order() {
    let value = json!({"b":1,"10":2,"2":3,"a":4,"01":5});
    let keys: Vec<&str> = strategy::entries(Some(&value))
        .iter()
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(keys, ["2", "10", "b", "a", "01"]);
}

#[test]
fn pacer_candidates_are_available_and_carry_models_and_runners() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("strategy.yaml"), STRATEGY).unwrap();
    let c = ctx(&dir, &[]);
    let strategy = strategy::load(&c).unwrap();
    let rows = backends::candidates(&c, &strategy);
    let pacer: Vec<&Value> = rows.iter().filter(|r| r["backend"] == "pacer").collect();
    assert_eq!(
        pacer[0].to_string(),
        r#"{"account":"ep","backend":"pacer","available":true,"liveTools":true,"capabilities":{"liveTools":true,"resume":false,"contextUsage":false,"models":"configured"},"models":[{"id":"m1","name":"Model One"},{"id":"m2","name":"m2"}],"runners":[{"id":"opencode#ep","model":"pacer-ep/m2"}],"isPlanner":false}"#
    );
    assert_eq!(pacer.len(), 1);
    // Executor rows: the claude account (default folder), and the endpoint account through opencode. Nothing
    // has passed the ask-mode check, so neither is available, and no CLI is run to say so.
    let executor: Vec<&Value> = rows.iter().filter(|r| r["backend"] == "executor").collect();
    let names: Vec<&str> = executor
        .iter()
        .map(|r| r["account"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["claude", "ep", "bare"]);
    assert_eq!(executor[0]["cli"], "claude-code");
    assert_eq!(executor[0]["available"], false);
    assert_eq!(
        executor[0]["reason"],
        "claude has not passed the ask-mode check yet."
    );
    assert_eq!(executor[1]["capabilities"]["models"], "none");
}

fn stub_cli(dir: &std::path::Path, name: &str, version: &str) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join(name);
    std::fs::write(&path, format!("#!/bin/sh\necho \"{version}\"\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn an_executor_row_is_available_only_for_the_cli_version_that_passed() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("strategy.yaml"), STRATEGY).unwrap();
    std::fs::create_dir_all(dir.path().join("state")).unwrap();
    let bin = dir.path().join("bin");
    let path = bin.to_str().unwrap().to_owned();
    let c = ctx(&dir, &[("PATH", path.as_str())]);
    let record = |version: Value, passed: bool| {
        std::fs::write(
            dir.path().join("state").join("assistant-selftest.json"),
            json!({"claude":{"account":"claude","version":version,"passed":passed,"reason":"no","at":1,"liveTools":true,"capabilities":["interrupt_receipt_v1"]}}).to_string(),
        )
        .unwrap();
    };
    let row = |c: &Ctx| {
        let strategy = strategy::load(c).unwrap();
        backends::candidates(c, &strategy)
            .into_iter()
            .find(|r| r["account"] == "claude" && r["backend"] == "executor")
            .unwrap()
    };
    // The record names 2.1.281 and the CLI prints it with its product name: the semver is what counts.
    stub_cli(dir.path(), "claude", "2.1.281 (Claude Code)");
    record(json!("2.1.281"), true);
    let ok = row(&c);
    assert_eq!(
        (ok["available"].clone(), ok["liveTools"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(ok["capabilities"]["contextUsage"], true);
    assert!(ok.get("reason").is_none());
    // The CLI changed since the pass: unavailable until a new pass. (A new file, so a new probe.)
    std::fs::remove_file(bin.join("claude")).unwrap();
    stub_cli(dir.path(), "claude", "2.2.0 (Claude Code)");
    let changed = row(&c);
    assert_eq!(changed["available"], false);
    assert_eq!(
        changed["reason"],
        "claude changed since claude passed the ask-mode check."
    );
    // A failed record says why; and a missing CLI cannot match a recorded version.
    record(json!("2.2.0"), false);
    assert_eq!(row(&c)["reason"], "claude failed the ask-mode check: no");
    record(json!("2.2.0"), true);
    std::fs::remove_file(bin.join("claude")).unwrap();
    assert_eq!(
        row(&c)["reason"],
        "claude changed since claude passed the ask-mode check."
    );
}

#[test]
fn a_blocked_or_disabled_runner_hides_its_executor_row() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("strategy.yaml"), STRATEGY).unwrap();
    let c = ctx(&dir, &[]);
    let strategy = strategy::load(&c).unwrap();
    let names = |c: &Ctx| -> Vec<String> {
        backends::candidates(c, &strategy)
            .iter()
            .filter(|r| r["backend"] == "executor")
            .map(|r| r["account"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(names(&c), ["claude", "ep", "bare"]);
    std::fs::write(
        dir.path().join("blocked.json"),
        json!({"claude":{"until":null,"reason":"Paused by user"},"bare":{"until":1.0,"reason":"old"}}).to_string(),
    )
    .unwrap();
    // `claude` is held; `bare`'s block ran out at second 1.
    assert_eq!(names(&c), ["ep", "bare"]);
}

#[test]
fn local_midnight_matches_set_hours() {
    let zone: chrono_tz::Tz = "Asia/Ho_Chi_Minh".parse().unwrap();
    // 2023-11-14T22:13:20Z is 05:13:20 on the 15th in UTC+7.
    assert_eq!(local_midnight(1_700_000_000.0, zone), Some(1_699_981_200.0));
    // America/Santiago skipped 2022-09-11 00:00 to 01:00; JavaScript lands on 01:00 (04:00Z).
    let santiago: chrono_tz::Tz = "America/Santiago".parse().unwrap();
    assert_eq!(
        local_midnight(1_662_908_400.0, santiago),
        Some(1_662_868_800.0)
    );
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        local_zone(&ctx(&dir, &[("TZ", "UTC")])),
        Some(chrono_tz::UTC)
    );
    assert_eq!(local_zone(&ctx(&dir, &[("TZ", "UTC+7")])), None);
}

struct Fixed(Value);
impl CachedStatus for Fixed {
    fn status<'a>(&'a self, _: &'a Ctx) -> OpFuture<'a> {
        let value = self.0.clone();
        Box::pin(async move { Ok(value) })
    }
}

struct Failing;
impl CachedStatus for Failing {
    fn status<'a>(&'a self, _: &'a Ctx) -> OpFuture<'a> {
        Box::pin(async { Err(CoreError::new(Code::Unavailable, "status is warming up")) })
    }
}

fn save(c: &Ctx, params: Value) -> Result<Value, CoreError> {
    futures_lite(assistant_settings_set(c, params))
}

/// Runs an op future to completion on the test's own runtime.
fn futures_lite<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn status_of(c: &Ctx, source: &dyn CachedStatus) -> Value {
    futures_lite(admission::status_with(c, source)).unwrap()
}

#[test]
fn a_fresh_home_is_not_set_up() {
    let dir = tempfile::tempdir().unwrap();
    let plain = ctx(&dir, &[("TZ", "UTC")]);
    let status = futures_lite(assistant_status(&plain, json!({}))).unwrap();
    assert_eq!(
        status.to_string(),
        r#"{"available":false,"configured":false,"liveTools":false,"reason":"The assistant is not set up.","hint":"Choose an account in Settings › Assistant.","limits":{"maxInputTokens":32000,"maxOutputTokens":8000,"maxToolRounds":6,"turnsPerDay":50,"deadlineMs":120000},"retention":{"days":30,"conversations":200},"rev":1,"today":{"turns":0,"input":0,"output":0}}"#
    );
}

#[test]
fn settings_save_with_a_revision_and_check_account_and_model() {
    let dir = tempfile::tempdir().unwrap();
    let plain = ctx(&dir, &[("TZ", "UTC")]);
    std::fs::write(dir.path().join("strategy.yaml"), STRATEGY).unwrap();
    let saved = save(&plain, json!({"runner":null,"account":"ep","expect_rev":1})).unwrap();
    assert_eq!(saved["rev"], 2);
    let conflict = save(&plain, json!({"runner":null,"account":null,"expect_rev":1})).unwrap_err();
    assert_eq!(
        (conflict.code, conflict.data.unwrap()["rev"].clone()),
        (Code::Conflict, json!(2))
    );
    // An account that cannot answer is refused with where to add one.
    let refused = save(
        &plain,
        json!({"runner":null,"account":"bare","expect_rev":2}),
    )
    .unwrap_err();
    assert_eq!(refused.message, "Choose an endpoint account with a model.");
    assert_eq!(
        refused.hint.as_deref(),
        Some("Add one in Settings › Accounts.")
    );
    // A model the account does not offer is refused with the ones it does.
    let model =
        |m: &str| json!({"runner":null,"account":"ep","backend":"pacer","model":m,"expect_rev":2});
    let refused = save(&plain, model("nope")).unwrap_err();
    assert_eq!(
        (refused.code, refused.message.as_str()),
        (Code::InvalidInput, "ep does not offer that model.")
    );
    assert_eq!(refused.hint.as_deref(), Some("Choose one of: m1, m2."));
    // A configured one is accepted, and a runner's model counts as offered.
    assert_eq!(save(&plain, model("m1")).unwrap()["model"], "m1");
    assert_eq!(
        save(
            &plain,
            json!({"runner":null,"account":"ep","model":"pacer-ep/m2","expect_rev":3})
        )
        .unwrap()["model"],
        "pacer-ep/m2"
    );
    // A save that says nothing of where it runs needs no check; a model with no account is refused.
    assert_eq!(
        save(&plain, json!({"limits":{"turnsPerDay":9},"expect_rev":4})).unwrap()["limits"]["turnsPerDay"],
        9
    );
    let off = save(&plain, json!({"runner":null,"account":null,"expect_rev":5})).unwrap();
    assert_eq!(off["account"], Value::Null);
    let lonely = save(&plain, json!({"model":"m1","expect_rev":6})).unwrap_err();
    assert_eq!(lonely.message, "Choose an account before its model.");
}

#[test]
fn the_executor_backend_checks_accounts_and_models_through_its_cli() {
    let dir = tempfile::tempdir().unwrap();
    let plain = ctx(&dir, &[("TZ", "UTC")]);
    std::fs::write(
        dir.path().join("strategy.yaml"),
        STRATEGY.replace(
            "  bare:",
            "  codex1: {kind: codex, source: default}\n  bare:",
        ),
    )
    .unwrap();
    let rev_of = |c: &Ctx| {
        futures_lite(assistant_settings_get(c, json!({}))).unwrap()["rev"]
            .as_i64()
            .unwrap()
    };
    let exec = |account: &str, rev: i64| json!({"runner":null,"account":account,"backend":"executor","expect_rev":rev});
    // claude, codex (default folders) and the endpoint account (through opencode) can be driven; a missing one cannot.
    for account in ["claude", "codex1", "ep"] {
        let r = save(&plain, exec(account, rev_of(&plain)));
        assert!(r.is_ok(), "{account}: {r:?}");
        let rev = futures_lite(assistant_settings_get(&plain, json!({}))).unwrap()["rev"]
            .as_i64()
            .unwrap();
        // Back to a clean slate for the next account.
        save(
            &plain,
            json!({"runner":null,"account":null,"backend":"pacer","expect_rev":rev}),
        )
        .unwrap();
    }
    let rev = futures_lite(assistant_settings_get(&plain, json!({}))).unwrap()["rev"]
        .as_i64()
        .unwrap();
    let refused = save(
        &plain,
        json!({"runner":null,"account":"missing","backend":"executor","expect_rev":rev}),
    )
    .unwrap_err();
    assert_eq!(
        refused.message,
        "Choose an opencode, Claude Code or Codex account."
    );
    // opencode chooses its own model; claude reports a list, and until it has, none is offered.
    let opencode = save(
        &plain,
        json!({"runner":null,"account":"ep","backend":"executor","model":"m1","expect_rev":rev}),
    )
    .unwrap_err();
    assert_eq!(opencode.message, "The model of ep is not chosen here.");
    assert_eq!(
        opencode.hint.as_deref(),
        Some("It comes from the agent in Settings › Dispatcher › Agents.")
    );
    let claude = save(&plain, json!({"runner":null,"account":"claude","backend":"executor","model":"opus","expect_rev":rev})).unwrap_err();
    assert_eq!(
        claude.hint.as_deref(),
        Some("Its models are listed after its first answer.")
    );
    // Once the CLI reported models, the account offers them, listed in the refusal and accepted.
    with_db(&plain, |db| {
        db.execute("INSERT INTO assistant_models(account,models,at,adapter) VALUES('claude',?,1.0,'claude-code')", [json!([{"id":"opus","name":"Opus"},{"id":"bad id"},{"id":"sonnet"}]).to_string()])?;
        Ok(())
    })
    .unwrap();
    let saved = save(&plain, json!({"runner":null,"account":"claude","backend":"executor","model":"opus","expect_rev":rev})).unwrap();
    assert_eq!(saved["model"], "opus");
    let rev = saved["rev"].as_i64().unwrap();
    let other = save(&plain, json!({"runner":null,"account":"claude","backend":"executor","model":"haiku","expect_rev":rev})).unwrap_err();
    assert_eq!(other.hint.as_deref(), Some("Choose one of: opus, sonnet."));
}

fn configured(dir: &tempfile::TempDir, extra: &str) -> Ctx {
    let plain = ctx(dir, &[("TZ", "UTC")]);
    std::fs::write(
        dir.path().join("strategy.yaml"),
        format!("{STRATEGY}{extra}"),
    )
    .unwrap();
    save(&plain, json!({"runner":null,"account":"ep","expect_rev":1})).unwrap();
    plain
}

fn account_status(rows: Value, mode: &str) -> Fixed {
    Fixed(json!({"mode":mode,"accounts":rows}))
}

#[test]
fn admission_reads_the_cached_usage_and_keeps_the_account_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let plain = configured(&dir, "dispatch: {reservePct: 10}\n");
    let ok = status_of(
        &plain,
        &account_status(
            json!([{"name":"ep","verdict":"OK","usedPct":50}]),
            "balanced",
        ),
    );
    assert_eq!(
        (
            ok["available"].clone(),
            ok["backend"].clone(),
            ok["liveTools"].clone()
        ),
        (json!(true), json!("pacer"), json!(true))
    );
    assert!(ok.get("reason").is_none());
    assert_eq!(ok["capabilities"]["models"], "configured");
    // No capacity left, and inside the reserve: the account stays, with the reason.
    let out = status_of(
        &plain,
        &account_status(
            json!([{"name":"ep","verdict":"EXHAUSTED","usedPct":100}]),
            "balanced",
        ),
    );
    assert_eq!(
        (out["available"].clone(), out["reason"].clone()),
        (json!(false), json!("ep has no capacity left."))
    );
    assert_eq!(
        out["hint"],
        "The assistant stays on the account you chose. It never moves to another one."
    );
    let near = status_of(
        &plain,
        &account_status(
            json!([{"name":"ep","verdict":"OK","usedPct":91}]),
            "balanced",
        ),
    );
    assert_eq!(near["reason"], "ep is within its 10% reserve.");
    // Another account's row says nothing about this one.
    let other = status_of(
        &plain,
        &account_status(
            json!([{"name":"x","verdict":"EXHAUSTED","usedPct":100}]),
            "balanced",
        ),
    );
    assert_eq!(other["available"], true);
    // A status that cannot be read is the reason, with no hint, never a crash.
    let down = status_of(&plain, &Failing);
    assert_eq!(
        (down["available"].clone(), down["reason"].clone()),
        (json!(false), json!("status is warming up"))
    );
    assert!(down.get("hint").is_none());
}

#[test]
fn admission_pauses_for_the_planners_budget_and_the_daily_limit() {
    let dir = tempfile::tempdir().unwrap();
    let plain = configured(&dir, "");
    // The planner's account is the one the assistant answers on.
    std::fs::write(
        dir.path().join("strategy.yaml"),
        STRATEGY.replace("planner: claude-code#claude", "planner: opencode#ep"),
    )
    .unwrap();
    let strict = status_of(&plain, &account_status(json!([]), "strict"));
    assert_eq!(
        strict["reason"],
        "OpenCode is in Strict mode. The assistant is paused to save the planner's budget."
    );
    let emergency = status_of(&plain, &account_status(json!([]), "emergency"));
    assert!(emergency["reason"].as_str().unwrap().contains("Emergency"));
    assert_eq!(
        status_of(&plain, &account_status(json!([]), "balanced"))["available"],
        true
    );
    // The daily cap counts turns since local midnight, from the usage rows.
    save(&plain, json!({"limits":{"turnsPerDay":2},"expect_rev":2})).unwrap();
    with_db(&plain, |db| {
        db.execute_batch("INSERT INTO assistant_usage(turn_id,conversation_id,at,account,input,output) VALUES('a','c',1699999000,'ep',5,7),('b','c',1699999100,'ep',1,1),('old','c',1.0,'ep',9,9)")?;
        Ok(())
    })
    .unwrap();
    let limited = status_of(&plain, &account_status(json!([]), "balanced"));
    assert_eq!(
        limited["reason"],
        "The assistant reached its limit of 2 turns today."
    );
    assert_eq!(
        limited["hint"],
        "The limit resets at midnight, or raise it in Settings."
    );
    assert_eq!(limited["today"], json!({"turns":2,"input":6,"output":8}));
}

#[test]
fn admission_on_the_executor_backend_needs_the_ask_mode_check() {
    let dir = tempfile::tempdir().unwrap();
    let plain = ctx(&dir, &[("TZ", "UTC")]);
    std::fs::write(dir.path().join("strategy.yaml"), STRATEGY).unwrap();
    save(
        &plain,
        json!({"runner":null,"account":"claude","backend":"executor","expect_rev":1}),
    )
    .unwrap();
    let status = status_of(&plain, &account_status(json!([]), "balanced"));
    assert_eq!(status["available"], false);
    assert_eq!(
        status["reason"],
        "claude has not passed the ask-mode check yet."
    );
    assert_eq!(
        status["hint"],
        "Run the ask-mode check in Settings › Assistant."
    );
    // The CLI the account is driven through is named even while unavailable.
    assert_eq!(
        (status["cli"].clone(), status["backend"].clone()),
        (json!("claude-code"), json!("executor"))
    );
    assert_eq!(status["liveTools"], false);
    // A missing account, on either backend, is "no longer available".
    with_db(&plain, |db| {
        Ok(db.execute("UPDATE assistant_settings SET account='gone'", [])?)
    })
    .unwrap();
    let gone = status_of(&plain, &account_status(json!([]), "balanced"));
    assert_eq!(
        gone["reason"],
        "The account chosen for the assistant is no longer available."
    );
}

#[test]
fn settings_that_fail_the_schema_are_an_internal_error_not_a_forward() {
    let dir = tempfile::tempdir().unwrap();
    let plain = ctx(&dir, &[("TZ", "UTC")]);
    save(
        &plain,
        json!({"runner":null,"account":null,"limits":{"turnsPerDay":3},"expect_rev":1}),
    )
    .unwrap();
    with_db(&plain, |db| {
        Ok(db.execute("UPDATE assistant_settings SET retention='{\"days\":0}'", [])?)
    })
    .unwrap();
    for error in [
        futures_lite(assistant_settings_get(&plain, json!({}))).unwrap_err(),
        save(&plain, json!({"runner":null,"account":null,"expect_rev":2})).unwrap_err(),
        futures_lite(assistant_status(&plain, json!({}))).unwrap_err(),
    ] {
        assert_eq!(
            (error.code, error.message.as_str()),
            (Code::Internal, "Stored assistant settings are not valid.")
        );
    }
}

#[test]
fn a_card_refresh_redraws_from_the_task_and_clears_the_decision() {
    let dir = tempfile::tempdir().unwrap();
    let plain = ctx(&dir, &[("TZ", "UTC")]);
    std::fs::write(dir.path().join("strategy.yaml"), STRATEGY).unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    store
        .insert(&json!({"id":"t-20261211-000000-abcd","rev":7,"state":"running","title":"Fix the login bug","executor":"codex#team@box","brief":{"goal":"Fix the login bug","repo":"r"},"attempts":[],"createdAt":1.0}), 1.0)
        .unwrap();
    drop(store);
    let card = json!({"id":"k1","op":"task.stop","params":{"id":"t-20261211-000000-abcd","expect_rev":3},"title":"Stop task","summary":"s","editable":[],"why":"w","state":"stale","result":"was stale","decidedAt":5,"question":"old?","facts":[]});
    with_db(&plain, |db| {
        db.execute_batch("INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('c','C',1,1)")?;
        db.execute("INSERT INTO assistant_turns(id,conversation_id,seq,at,question,state,scope,cards) VALUES('t','c',1,1,'q','done','{}',?)", [json!([card]).to_string()])?;
        Ok(())
    })
    .unwrap();
    let refreshed = futures_lite(assistant_card_refresh(
        &plain,
        json!({"turnId":"t","cardId":"k1"}),
    ))
    .unwrap();
    assert_eq!(refreshed["state"], "pending");
    assert_eq!(
        refreshed["params"],
        json!({"id":"t-20261211-000000-abcd","expect_rev":7})
    );
    assert!(refreshed.get("result").is_none() && refreshed.get("decidedAt").is_none());
    assert_eq!(
        refreshed["question"],
        "Stop Fix the login bug on Codex · team on box?"
    );
    assert_eq!(
        refreshed["facts"],
        json!([{"label":"Task","value":"Fix the login bug · Working"},{"label":"Runs on","value":"Codex · team on box"},{"label":"Changes","value":"Stops the task and the work under it."}])
    );
    // Unknown turn or card, and a task that is gone, each say so.
    for (params, message) in [
        (
            json!({"turnId":"nope","cardId":"k1"}),
            "Unknown action card.",
        ),
        (
            json!({"turnId":"t","cardId":"nope"}),
            "Unknown action card.",
        ),
    ] {
        let error = futures_lite(assistant_card_refresh(&plain, params)).unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (Code::NotFound, message)
        );
    }
    with_db(&plain, |db| Ok(db.execute("UPDATE assistant_turns SET cards=?", [json!([{"id":"k2","op":"navigate","params":{"to":"tasks"},"state":"done","question":"q","facts":[1]}]).to_string()])?)).unwrap();
    let missing = futures_lite(assistant_card_refresh(
        &plain,
        json!({"turnId":"t","cardId":"k2"}),
    ))
    .unwrap_err();
    assert_eq!(missing.message, "That task no longer exists.");
}

#[test]
fn a_task_title_is_redacted_before_it_is_drawn_on_a_card() {
    let dir = tempfile::tempdir().unwrap();
    let plain = ctx(&dir, &[("TZ", "UTC"), ("EP_KEY", "hunter2-super-secret")]);
    std::fs::write(
        dir.path().join("strategy.yaml"),
        STRATEGY.replace("key: none", "key: \"env:EP_KEY\""),
    )
    .unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    store
        .insert(&json!({"id":"t-20261211-000000-abce","rev":1,"state":"queued","title":"Rotate hunter2-super-secret now","brief":{"goal":"g","repo":"r"},"attempts":[],"createdAt":1.0}), 1.0)
        .unwrap();
    drop(store);
    let card = json!({"id":"k","op":"dispatch.retry","params":{"id":"t-20261211-000000-abce"},"state":"pending"});
    with_db(&plain, |db| {
        db.execute_batch("INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('c','C',1,1)")?;
        db.execute("INSERT INTO assistant_turns(id,conversation_id,seq,at,question,state,scope,cards) VALUES('t','c',1,1,'q','done','{}',?)", [json!([card]).to_string()])?;
        Ok(())
    })
    .unwrap();
    let refreshed = futures_lite(assistant_card_refresh(
        &plain,
        json!({"turnId":"t","cardId":"k"}),
    ))
    .unwrap();
    let text = refreshed.to_string();
    assert!(!text.contains("hunter2"), "{text}");
    assert_eq!(refreshed["question"], "Retry Rotate [redacted] now?");
}

#[test]
fn history_and_delete_leave_retention_to_the_loop_and_remove_the_directories() {
    let dir = tempfile::tempdir().unwrap();
    let plain = ctx(&dir, &[("TZ", "UTC")]);
    with_db(&plain, |db| {
        db.execute_batch("INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('ancient','Old',1.0,1.0),('c1','New',1699999999,1699999999)")?;
        Ok(())
    })
    .unwrap();
    let root = housekeeping::conversations_dir(&plain);
    for name in ["ancient", "c1", "selftest-1"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("f"), "x").unwrap();
    }
    // Reading History no longer sweeps: the old conversation is still listed.
    let page = futures_lite(assistant_conversations(&plain, json!({}))).unwrap();
    assert_eq!(page["conversations"].as_array().unwrap().len(), 2);
    // Deleting one conversation removes its directory and no other.
    futures_lite(assistant_delete(&plain, json!({"id":"c1"}))).unwrap();
    assert!(!root.join("c1").exists() && root.join("ancient").exists());
    // An id that cannot name a directory never reaches the file system.
    let error = futures_lite(assistant_delete(&plain, json!({"id":"../x"}))).unwrap_err();
    assert_eq!(error.code, Code::NotFound);
    futures_lite(assistant_delete(&plain, json!({}))).unwrap();
    assert!(!root.exists());
}

fn started_and_reaped_pid() -> i64 {
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let pid = i64::from(child.id());
    child.wait().unwrap();
    pid
}

#[test]
fn one_pass_applies_retention_settles_dead_turns_and_prunes_directories() {
    let dir = tempfile::tempdir().unwrap();
    // 40 days on from the rows below; retention is the default 30.
    let late = Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        1_700_000_000.0 + 40.0 * 86400.0,
    );
    let dead = started_and_reaped_pid();
    let mine = owner::own().unwrap();
    with_db(&late, |db| {
        db.execute_batch(&format!(
            "INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('old','Old',1.0,1700000000),('fresh','Fresh',1.0,{fresh});
             INSERT INTO assistant_turns(id,conversation_id,seq,at,question,state,scope,pid,pid_start) VALUES
               ('t-old','old',1,1700000000,'q','done','{{}}',NULL,NULL),
               ('t-dead','fresh',1,{young},'q','running','{{}}',{dead},'0:1'),
               ('t-live','fresh',2,{young},'q','running','{{}}',{pid},'{start}');
             INSERT INTO assistant_items VALUES('t-old:q','t-old',1,'{{}}');
             INSERT INTO assistant_usage(turn_id,conversation_id,at,account,input,output) VALUES('t-old','old',1700000000,'ep',5,7);",
            fresh = 1_700_000_000.0 + 40.0 * 86400.0 - 10.0,
            young = 1_700_000_000.0 + 40.0 * 86400.0 - 20.0,
            pid = mine.pid,
            start = mine.start,
        ))?;
        Ok(())
    })
    .unwrap();
    let root = housekeeping::conversations_dir(&late);
    for name in ["old", "fresh", "selftest-run"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
    }
    std::fs::write(root.join("note"), "x").unwrap();
    let report = housekeeping::run(&late).unwrap();
    assert_eq!(
        report,
        housekeeping::Report {
            retained: 1,
            settled: 1,
            pruned: 2
        }
    );
    // Gone: the old conversation with its turns, items and directory. Kept: usage figures, the fresh one, selftest-*.
    let counts = with_db(&late, |db| {
        let n = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0));
        Ok((
            n("SELECT COUNT(*) FROM assistant_conversations")?,
            n("SELECT COUNT(*) FROM assistant_items")?,
            n("SELECT COUNT(*) FROM assistant_usage")?,
        ))
    })
    .unwrap();
    assert_eq!(counts, (1, 0, 1));
    assert!(
        !root.join("old").exists()
            && root.join("fresh").exists()
            && root.join("selftest-run").exists()
    );
    assert!(!root.join("note").exists());
    let turn = |id: &str| futures_lite(assistant_turn(&late, json!({"turnId":id}))).unwrap();
    assert_eq!(turn("t-dead")["state"], "error");
    assert!(
        turn("t-dead")["error"]
            .as_str()
            .unwrap()
            .contains("interrupted")
    );
    // The live owner's turn is untouched and holds the slot; the settled one does not.
    assert_eq!(turn("t-live")["state"], "running");
    assert_eq!(
        housekeeping::live_turn(&late).unwrap().as_deref(),
        Some("t-live")
    );
    // A second pass has nothing left to do.
    assert_eq!(
        housekeeping::run(&late).unwrap(),
        housekeeping::Report::default()
    );
}

#[test]
fn the_redactor_replaces_secrets_keys_and_the_home_path() {
    let r = redact::Redactor::new(
        vec!["hunter2-super-secret".into(), "ab".into()],
        "/home/me".into(),
    );
    assert_eq!(
        r.text("use hunter2-super-secret at /home/me/x"),
        "use [redacted] at ~/x"
    );
    assert_eq!(
        r.text("ab stays: too short to be a secret"),
        "ab stays: too short to be a secret"
    );
    for (input, expected) in [
        (
            "key sk-abcdefghijklmnopqrstuvwx here",
            "key [redacted] here",
        ),
        (
            "Authorization: Bearer abcdefgh1234",
            "Authorization: [redacted]",
        ),
        (
            "curl -H 'bearer abcdefgh1234'",
            "curl -H 'Bearer [redacted]'",
        ),
        (
            "password=hunter22 token: abcd",
            "password=[redacted] token: [redacted]",
        ),
        (
            "t-20261211-000000-abcd is kept",
            "t-20261211-000000-abcd is kept",
        ),
        (
            "eyJhbGciOiJI.eyJzdWIiOiIx.SflKxwRJSM tail",
            "[redacted] tail",
        ),
    ] {
        assert_eq!(r.text(input), expected, "{input}");
    }
    // A long high-entropy token goes; a long word does not; an ASCII-only case-folding keeps `Kelvin` out.
    assert_eq!(r.text("q9Zx8Lm2Vb7Nc4Td6Ws1Gf3Hj5Kp0Ra9Se"), "[redacted]");
    assert_eq!(
        r.text("internationalizationlocalizationmanagement"),
        "internationalizationlocalizationmanagement"
    );
    let pem = "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----";
    assert_eq!(r.text(&format!("a {pem} b")), "a [redacted] b");
}
