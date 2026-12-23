#![allow(clippy::unwrap_used, clippy::result_large_err)]
use super::*;
use std::collections::HashMap;

fn ctx(home: &std::path::Path, env: &[(&str, &str)]) -> Ctx {
    Ctx::with(
        home.into(),
        home.join(".pacer"),
        env.iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect::<HashMap<_, _>>(),
        1_700_000_000.123_4,
    )
}

fn seed(ctx: &Ctx, strategy: &str, observations: &[Value]) {
    std::fs::create_dir_all(ctx.pacer_home.join("state")).unwrap();
    std::fs::write(ctx.pacer_home.join("strategy.yaml"), strategy).unwrap();
    let mut state = open(ctx).unwrap();
    let db = state.tasks.connection().unwrap();
    for (i, o) in observations.iter().enumerate() {
        db.execute(
            "INSERT INTO work_observations(id,at,data) VALUES(?,?,?)",
            rusqlite::params![format!("o{i}"), i as f64, o.to_string()],
        )
        .unwrap();
    }
}

fn observation(method: &str, value: Value) -> Value {
    json!({"value": value, "source": "s", "scope": {"account": "codex", "runner": "codex"},
        "method": method, "state": "known", "observedAt": 1.0, "expiresAt": 4e9})
}

#[tokio::test]
async fn models_lists_declared_and_advertised_records() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), &[]);
    let models = json!({"models": [{"id": "gpt-5"}, {"id": "o9", "tier": "frontier"}]});
    let mut expired = observation("capabilities", json!({"tools": false}));
    expired["expiresAt"] = json!(1);
    seed(
        &ctx,
        "planner: codex\naccounts: {codex: {kind: codex}, claude: {kind: claude}}\nrunners: {codex: {models: [{id: gpt-5, tier: medium}]}, claude-code#claude: {}}\n",
        &[
            observation("models", models),
            observation("capabilities", json!({"tools": true})),
            expired,
        ],
    );
    let out = dispatch_models(&ctx, json!({})).await.unwrap();
    assert_eq!(out["models"].as_array().unwrap().len(), 2);
    assert_eq!(out["observedAt"], json!(1));
    let advertised: Vec<_> = out["advertised"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["model"]["id"].clone(), a["authorized"].clone()))
        .collect();
    assert_eq!(
        advertised,
        [(json!("gpt-5"), json!(true)), (json!("o9"), json!(false))]
    );
    let enforced = ctx_with_token(dir.path());
    assert_eq!(
        dispatch_models(&enforced, json!({}))
            .await
            .unwrap_err()
            .code,
        Code::NotAllowed
    );
}

fn ctx_with_token(home: &std::path::Path) -> Ctx {
    ctx(home, &[("PACER_ENFORCEMENT_TOKEN", "pet_x")])
}

#[tokio::test]
async fn refresh_answers_backoff_and_forwards_a_due_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), &[]);
    seed(
        &ctx,
        "planner: codex\naccounts: {codex: {kind: codex}}\n",
        &[],
    );
    let err = dispatch_refresh(&ctx, json!({"runner": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code, err.message.as_str()),
        (Code::InvalidInput, "Unknown runner")
    );
    let mut state = open(&ctx).unwrap();
    state
        .tasks
        .connection()
        .unwrap()
        .execute("INSERT INTO work_refresh(scope,attempted,retry_at,failures) VALUES('all',1,1800000000.5,0)", [])
        .unwrap();
    assert_eq!(
        dispatch_refresh(&ctx, json!({})).await.unwrap(),
        json!({"state": "backoff", "retryAt": 1_800_000_000.5, "observations": 0})
    );
}

#[tokio::test]
async fn consent_rewrites_the_schedule_with_javascript_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), &[]);
    let path = schedule_path(&ctx);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, r#"{"attempts":{"k":{"lastCostPct":1.0,"at":1e21}},"consent":{"b":"declined","7":"granted"},"x":1}"#).unwrap();
    let out = dispatch_enforcement_consent(&ctx, json!({"account": "a", "granted": true}))
        .await
        .unwrap();
    assert_eq!(out, json!({"account": "a", "consent": "granted"}));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        r#"{"consent":{"7":"granted","b":"declined","a":"granted"},"attempts":{"k":{"lastCostPct":1,"at":1e+21}}}"#
    );
}

#[test]
fn the_observations_loop_writes_known_rows_and_backs_off() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), &[]);
    seed(
        &ctx,
        "planner: codex\naccounts: {codex: {kind: codex}}\n",
        &[],
    );
    let status = json!({
        "generatedAt": 1_700_000_000.0,
        "providers": [{"id": "codex", "account": "codex", "installed": true, "stale": false, "windows": []}],
        "accounts": [{"name": "codex", "capturedAt": 1_700_000_000.0}],
    });
    let out = refresh_observations(&ctx, &status, None, false).unwrap();
    assert_eq!(out["state"], "ok");
    assert!(out["known"].as_u64().unwrap() >= 1, "{out}");
    let mut state = open(&ctx).unwrap();
    let rows: i64 = state
        .tasks
        .connection()
        .unwrap()
        .query_row("SELECT count(*) FROM work_observations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows as u64, out["known"].as_u64().unwrap());
    // The backoff row holds the next call off until it passes; `force` ignores it.
    assert_eq!(
        refresh_observations(&ctx, &status, None, false).unwrap()["state"],
        "backoff"
    );
    assert_eq!(
        refresh_observations(&ctx, &status, None, true).unwrap()["state"],
        "ok"
    );
    assert_eq!(
        refresh_observations(&ctx, &status, Some("nope"), true)
            .unwrap_err()
            .message,
        "Unknown runner"
    );
}

/// `refreshObservations` hands one `now` to the status and to the collector. A status stamped
/// later than the collector's millisecond clock reads as a clock error, turning every known
/// observation of an account with no usage capture into an error (state `partial`).
#[test]
fn a_status_computed_under_the_refresh_clock_gives_known_observations() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), &[]);
    seed(
        &ctx,
        "planner: codex\naccounts: {codex: {kind: codex, usage: unmetered}}\nrunners: {codex: {}}\n",
        &[],
    );
    let at = refresh_ctx(&ctx);
    assert_eq!(at.now, 1_700_000_000.123);
    let stamped = |generated: f64| {
        json!({"generatedAt": generated,
            "providers": [{"id": "codex", "account": "codex", "installed": true, "stale": false,
                "usage": "unmetered", "windows": []}],
            "accounts": [{"name": "codex", "capturedAt": null}]})
    };
    // The microseconds the context carries are after the collector's clock.
    let late = refresh_observations(&ctx, &stamped(ctx.now), None, true).unwrap();
    assert_eq!(
        (late["state"].as_str(), late["errors"].as_u64()),
        (Some("partial"), Some(2))
    );
    let out = refresh_observations(&ctx, &stamped(at.now), None, true).unwrap();
    assert_eq!(out["state"], "ok", "{out}");
    assert_eq!(
        (out["errors"].as_u64(), out["known"].as_u64()),
        (Some(0), Some(2))
    );
}

#[test]
fn the_schedule_reads_as_typescript_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), &[]);
    std::fs::create_dir_all(ctx.pacer_home.join("state")).unwrap();
    let path = schedule_path(&ctx);
    let read = |text: &str| {
        std::fs::write(&path, text).unwrap();
        let (consent, attempts) = read_schedule_js(&ctx);
        (Value::Object(consent), attempts)
    };
    assert_eq!(read("{not json"), (json!({}), json!({})));
    assert_eq!(read("[1]"), (json!({}), json!({})));
    assert_eq!(
        read(r#"{"consent":7,"attempts":null}"#),
        (json!({}), json!({}))
    );
    assert_eq!(
        read(r#"{"consent":"ab"}"#),
        (json!({"0": "a", "1": "b"}), json!({}))
    );
    assert_eq!(
        read(r#"{"consent":["x"],"attempts":{"k":1}}"#),
        (json!({"0": "x"}), json!({"k": 1}))
    );
    std::fs::remove_file(&path).unwrap();
    assert_eq!(read_schedule_js(&ctx).1, json!({}));
}

/// Installed observation plugins, faked: `answer` gives each ask's result, and the waits are kept.
struct Observers {
    rows: Vec<(&'static str, &'static str)>,
    answer: fn(&str, &Value) -> Option<Value>,
    asked: std::sync::Mutex<Vec<(String, Value, Duration)>>,
}

impl pacer_plugin_ops::consumers::ConsumerPlugins for Observers {
    fn entries(&self, _: &Ctx) -> Result<Vec<pacer_plugin_ops::public::Entry>, CoreError> {
        let row = |(id, state): &(&str, &str)| {
            serde_json::from_value(json!({
                "id": id, "manifest": {"contributes": {"observation": {}}}, "bundled": false,
                "grant": {}, "state": state, "error": null, "pid": null, "served": [],
                "protocol": null, "restarts": 0,
            }))
            .unwrap()
        };
        Ok(self.rows.iter().map(row).collect())
    }
    fn usage<'a>(
        &'a self,
        _: &'a Ctx,
        _: &'a str,
        _: pacer_plugin_ops::consumers::UsageAsk,
    ) -> pacer_plugin_ops::consumers::UsageAnswer<'a> {
        unreachable!()
    }
    fn notify(
        &self,
        _: &Ctx,
        _: &str,
        _: Value,
    ) -> Result<bool, pacer_plugin_ops::consumers::AskError> {
        unreachable!()
    }
    fn observe(&self, ctx: &Ctx, asks: Vec<(String, Value)>, wait: Duration) -> Vec<Option<Value>> {
        // Nothing of the store is held while plugins answer: another writer gets in.
        let mut other = open(ctx).unwrap();
        let db = other.tasks.connection().unwrap();
        db.execute_batch("BEGIN IMMEDIATE; COMMIT;").unwrap();
        let mut asked = self.asked.lock().unwrap();
        asks.into_iter()
            .map(|(id, params)| {
                let answer = (self.answer)(&id, &params);
                asked.push((id, params, wait));
                answer
            })
            .collect()
    }
    fn warn(&self, _: &str, _: &str) {}
}

/// The rows of `ask` as a plugin would write them, naming another source.
fn told(ask: &Value, value: Value) -> Value {
    json!([{"source": "status-cache", "scope": ask["scope"], "method": ask["method"],
        "state": "known", "observedAt": 1.0, "expiresAt": 4e9, "value": value}])
}

#[tokio::test]
async fn observation_plugins_are_asked_after_the_status_and_feed_the_models() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), &[]);
    seed(
        &ctx,
        "planner: codex\naccounts: {codex: {kind: codex}}\nrunners: {codex: {models: [{id: gpt-5, tier: medium}]}}\ndispatch: {timeoutMs: 2500}\n",
        &[],
    );
    let status = json!({"generatedAt": 1_700_000_000.0, "accounts": [{"name": "codex", "capturedAt": null}],
        "providers": [{"id": "codex", "account": "codex", "installed": true, "stale": false, "usage": "unmetered", "windows": []}]});
    let plain = refresh_observations(&ctx, &status, None, true).unwrap();
    let fake = std::sync::Arc::new(Observers {
        rows: vec![("fx-b", "idle"), ("fx-off", "disabled"), ("fx-a", "ready")],
        answer: |id, ask| match (id, ask["method"].as_str().unwrap()) {
            ("fx-b", _) => Some(json!([])),
            (_, "models") => Some(told(
                ask,
                json!({"models": [{"id": "gpt-5"}, {"id": "o9"}]}),
            )),
            (_, "capabilities") => Some(told(ask, json!({"tools": true}))),
            (_, "usage") => None,
            (_, "health") => Some(json!({"not": "a list"})),
            _ => Some(json!([])),
        },
        asked: std::sync::Mutex::default(),
    });
    let _guard = pacer_plugin_ops::consumers::set_provider(&ctx.pacer_home, fake.clone());
    let out = refresh_observations(&ctx, &status, None, true).unwrap();
    // Two scopes (the runner, and its model), two plugins, five methods; one wait for all.
    let asked = std::mem::take(&mut *fake.asked.lock().unwrap());
    assert_eq!(asked.len(), 20);
    let ids: Vec<&str> = asked[..10].iter().map(|(id, ..)| id.as_str()).collect();
    assert_eq!(ids, [vec!["fx-a"; 5], vec!["fx-b"; 5]].concat());
    assert_eq!(asked[0].1["method"], "models");
    assert!(
        asked
            .iter()
            .all(|(.., wait)| *wait == Duration::from_millis(2500))
    );
    assert!(
        asked[0].1["scope"].get("binding").is_none()
            && asked[10].1["scope"].get("binding").is_some()
    );
    // Per scope: two rows, two failures. An empty answer adds nothing.
    assert_eq!(
        out["observations"].as_u64(),
        Some(plain["observations"].as_u64().unwrap() + 8)
    );
    assert_eq!(
        (out["state"].as_str(), out["errors"].as_u64()),
        (Some("partial"), Some(4))
    );
    assert_eq!(
        out["known"].as_u64(),
        Some(plain["known"].as_u64().unwrap() + 4)
    );
    assert_eq!(
        out["retryAt"],
        json!(1_700_000_060.123),
        "30 s doubled once"
    );
    // What they know reaches the inventory routing reads, under the plugin's own name.
    let models = dispatch_models(&ctx, json!({})).await.unwrap();
    let sources: Vec<&str> = (models["advertised"].as_array().unwrap().iter())
        .map(|m| m["source"].as_str().unwrap())
        .collect();
    assert_eq!(sources, ["plugin:fx-a"; 4], "{models}");
}
