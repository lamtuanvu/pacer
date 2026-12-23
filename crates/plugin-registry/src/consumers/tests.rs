#![allow(clippy::unwrap_used)]
use super::*;
use pacer_plugin_host::{ReadResource, SpawnMode};
use serde_json::json;

#[test]
fn a_reading_is_checked_as_the_typescript_schema_checks_it() {
    let window =
        json!({"name": "5h", "usedPct": 10, "resetsAt": null, "lengthS": 18000, "paced": true});
    let good =
        json!({"windows": [window], "capturedAt": 5.5, "stale": false, "extra": {"kept": 1}});
    assert!(reading::valid(&good));
    let fact = json!({"id": "f", "scope": {"account": "codex", "identity": "x"}, "source": "execution",
        "observedAt": null, "validUntil": 9, "reason": "r"});
    let with = |key: &str, value: Value| {
        let mut out = good.clone();
        out[key] = value;
        reading::valid(&out)
    };
    let filed = |value: Value| {
        let mut one = fact.clone();
        one["value"] = value;
        json!({"availability": [one], "budget": [], "spending": []})
    };
    assert!(with("evidence", filed(json!("ready"))));
    assert!(with("alternatives", json!([good])));
    assert!(with("source", json!("session-log")));
    for (key, value) in [
        ("windows", json!(null)),
        ("windows", json!([{"name": "5h"}])),
        ("capturedAt", json!("now")),
        ("stale", json!(null)),
        ("source", json!("execution")),
        ("error", json!(null)),
        ("spendUsd", json!("3")),
        ("alternatives", json!([{"windows": []}])),
        (
            "availability",
            json!({"state": "gone", "reason": "", "validUntil": null}),
        ),
        ("evidence", filed(json!("gone"))),
        ("spending", json!({"creditsAvailable": true})),
    ] {
        assert!(!with(key, value.clone()), "{key}: {value}");
    }
    assert!(!reading::valid(&json!([])));
}

#[test]
fn a_notifier_is_issued_the_platforms_one_command_with_the_text_last() {
    let mac = notify_command("macos", "T; $(x)", "-b");
    assert_eq!(mac.len(), 1);
    assert_eq!(mac[0].argv[0], "osascript");
    assert_eq!(mac[0].argv[7..], ["T; $(x)", "-b"]);
    assert_eq!(mac[0].timeout_ms, 5000);
    assert_eq!(
        notify_command("linux", "T", "B")[0].argv,
        ["notify-send", "--", "T", "B"]
    );
    assert!(notify_command("windows", "T", "B").is_empty());
}

#[test]
fn only_the_plugins_own_error_reply_loses_the_code() {
    let text = "plugin fx: plugin process is unavailable: {\"message\":\"no login\",\"data\":{\"code\":\"x\"}}";
    assert_eq!(own_reply("fx", text).as_deref(), Some("no login"));
    assert_eq!(
        own_reply(
            "fx",
            "plugin fx: plugin process is unavailable: stdout closed"
        ),
        None
    );
    assert_eq!(own_reply("fx", "plugin fx is disabled"), None);
}

fn logs(path: &str, usage: bool) -> CallSeal {
    let mut seal = CallSeal {
        feature: Some(FeatureCall { usage }),
        account_home: Some("/acct".into()),
        ..CallSeal::default()
    };
    seal.resources.reads = vec![ReadResource {
        path: path.into(),
        kind: "codex-logs".into(),
    }];
    seal
}

/// What `usage.read` alone may be issued, and only for its own account.
#[test]
fn only_a_usage_call_is_issued_the_accounts_logs_and_a_live_read() {
    assert_eq!(logs("/acct/sessions", true).validate(), Ok(()));
    assert!(logs("/acct", true).validate().is_err());
    assert!(logs("/other/sessions", true).validate().is_err());
    assert!(logs("/acct/sessions", false).validate().is_err());

    let live = |feature, mode| {
        let mut seal = CallSeal {
            feature,
            account_home: Some("/acct".into()),
            ..CallSeal::default()
        };
        seal.resources.commands = vec![CommandResource {
            argv: vec!["codex".into(), "app-server".into()],
            timeout_ms: 1000,
            mode,
            ..CommandResource::default()
        }];
        seal.validate().is_ok()
    };
    let usage = Some(FeatureCall { usage: true });
    let notifier = Some(FeatureCall { usage: false });
    assert!(live(usage, Some(SpawnMode::CodexLive)));
    assert!(live(notifier, None), "a program that is not installed");
    assert!(!live(notifier, Some(SpawnMode::CodexLive)));
    assert!(!live(usage, Some(SpawnMode::SessionDuplex)));
    assert!(
        !live(None, None),
        "a bare name is refused for any other call"
    );
}

/// `CallAdmission`: 8 run, 32 wait, the rest are refused, and an ended call frees its place.
#[tokio::test]
async fn at_most_forty_calls_are_held() {
    let admission = Admission::new();
    let soon = || Instant::now() + Duration::from_millis(50);
    let mut running = Vec::new();
    for _ in 0..RUNNING {
        running.push(admission.enter(soon()).await.unwrap());
    }
    let waiting = join_all((0..WAITING).map(|_| admission.enter(soon())));
    let (waited, refused) = tokio::join!(waiting, async {
        tokio::task::yield_now().await;
        admission.enter(soon()).await
    });
    assert!(
        waited
            .iter()
            .all(|w| matches!(w, Err(CallError::Timeout(_))))
    );
    let refusal = refused.err().unwrap();
    assert_eq!(refusal.message(), "plugin registry call capacity exhausted");
    running.pop();
    assert!(admission.enter(soon()).await.is_ok());
}
