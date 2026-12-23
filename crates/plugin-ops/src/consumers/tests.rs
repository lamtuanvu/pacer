#![allow(clippy::unwrap_used)]
use super::*;
use std::sync::Mutex;

fn entry(id: &str, bundled: bool, state: &str, points: &[&str]) -> Entry {
    let contributes: serde_json::Map<String, Value> =
        points.iter().map(|p| ((*p).into(), json!({}))).collect();
    serde_json::from_value(json!({
        "id": id, "manifest": {"contributes": contributes}, "bundled": bundled, "grant": {},
        "state": state, "error": null, "pid": null, "served": [], "protocol": null, "restarts": 0,
    }))
    .unwrap()
}

/// `list()` order and its `enabled`: unlike `findAll`, a failing plugin is asked too (and fails).
#[test]
fn observers_are_the_enabled_ones_in_locale_order() {
    let entries = [
        entry("b", false, "ready", &["observation"]),
        entry("off", false, "disabled", &["observation"]),
        entry("ungranted", false, "needs_grant", &["observation"]),
        entry("other", false, "ready", &["usage"]),
        entry("C", false, "failing", &["observation"]),
        entry("a", false, "idle", &["observation", "usage"]),
    ];
    assert_eq!(observers(&entries), ["a", "b", "C"]);
}

/// Answers `usage.read` with what it was given, once.
struct Fake(Mutex<Option<Result<Value, AskError>>>);
impl ConsumerPlugins for Fake {
    fn entries(&self, _: &Ctx) -> Result<Vec<Entry>, CoreError> {
        Ok(vec![
            entry("pacer-usage", true, "ready", &["usage"]),
            entry("fx", false, "idle", &[]),
        ])
    }
    fn usage<'a>(&'a self, _: &'a Ctx, _: &'a str, _: UsageAsk) -> UsageAnswer<'a> {
        let answer = self.0.lock().unwrap().take().unwrap();
        Box::pin(async move { answer })
    }
    fn notify(&self, _: &Ctx, _: &str, _: Value) -> Result<bool, AskError> {
        unreachable!()
    }
    fn observe(&self, _: &Ctx, _: Vec<(String, Value)>, _: Duration) -> Vec<Option<Value>> {
        unreachable!()
    }
    fn warn(&self, _: &str, _: &str) {}
}

#[tokio::test]
async fn a_usage_reply_keeps_only_pacers_own_code_and_ends_with_the_service() {
    let ctx = Ctx::with("/h".into(), "/h/consumers-test".into(), HashMap::new(), 0.0);
    let fake = Arc::new(Fake(Mutex::new(None)));
    let guard = set_provider(&ctx.pacer_home, fake.clone());
    let rows: Vec<String> = installed(&ctx).unwrap().into_iter().map(|e| e.id).collect();
    assert_eq!(rows, ["fx"], "the bundled row is the feature's own");
    let ask = async |answer| {
        *fake.0.lock().unwrap() = Some(answer);
        usage_reply(
            &ctx,
            "fx",
            &json!({"params": {}, "resources": {}, "accountHome": null}),
        )
        .await
    };
    assert_eq!(
        ask(Ok(json!({"w": 1}))).await.unwrap(),
        json!({"reading": {"w": 1}})
    );
    let own = ask(Err(AskError::Plugin("no login".into()))).await.unwrap();
    assert_eq!(own, json!({"thrown": "CoreError: no login"}));
    let refused = CoreError::new(Code::PluginRefused, "bad");
    let error = ask(Err(AskError::Pacer(refused))).await.unwrap_err();
    assert!(matches!(error.code, Code::PluginRefused));
    drop(guard);
    assert!(installed(&ctx).unwrap().is_empty());
    assert!(usage_reply(&ctx, "fx", &json!({})).await.is_err());
}
