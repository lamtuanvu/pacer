#![allow(clippy::unwrap_used)]
//! S5.15: serial notification ticks with core off and all effects injected.
//! No service/agent/OS notifier is launched; Sandbox supplies the normal tripwire
//! and command stubs, while Ctx supplies a deterministic clock.
use pacer_acceptance::{Mode, Opts, Sandbox};
use pacer_events::{Notifier, RecordingNotifier};
use pacer_foundation::{Ctx, fsutil};
use pacer_notify::{
    apply_attention, change_attention, decide_and_notify, decide_and_notify_with_diagnostic,
};
use pacer_read_model::attention::Facts;
use serde_json::{Value, json};
use std::{cell::RefCell, sync::Arc};

fn setup() -> (Sandbox, Ctx, Arc<RecordingNotifier>, Arc<dyn Notifier>) {
    let sb = Sandbox::for_library(Opts::core_off());
    assert_eq!(sb.mode(), Mode::CoreOff);
    for command in ["osascript", "notify-send"] {
        assert!(sb.stubs_dir().join(command).is_file());
    }
    let ctx = Ctx::with(
        sb.home(),
        sb.pacer_home(),
        [
            ("PACER_CORE".into(), "off".into()),
            ("PACER_LOGIN_ENV".into(), "off".into()),
        ]
        .into(),
        10_000.0,
    );
    let recording = Arc::new(RecordingNotifier::new());
    let notifier: Arc<dyn Notifier> = recording.clone();
    (sb, ctx, recording, notifier)
}

fn snapshot() -> Value {
    json!({"tasks":[{"id":"t1","title":"Task","goal":"Task","state":"needs_input","source":"ui",
        "updatedAt":9900,"question":{"text":"Choose a color","at":9900}}],
        "attention":[{"id":"poison:derived-row","notify":"important"}]})
}
fn ledger(ctx: &Ctx) -> Value {
    fsutil::read_json(&ctx.pacer_home.join("state/notified.json")).unwrap()
}

#[test]
fn needs_input_notifies_once_and_cooldown_covers_reappearing_item() {
    let (sb, mut ctx, recording, notifier) = setup();
    decide_and_notify(&ctx, &Facts::partial(&snapshot()), &[], &notifier).unwrap();
    assert_eq!(recording.messages().len(), 1);
    assert_eq!(recording.messages()[0].body, "Choose a color");
    assert_eq!(ledger(&ctx)["question:t1:10000"].as_f64(), Some(10_000.0));
    ctx.now += 60.0;
    decide_and_notify(&ctx, &Facts::partial(&snapshot()), &[], &notifier).unwrap();
    assert_eq!(recording.messages().len(), 1);
    decide_and_notify(
        &ctx,
        &Facts::partial(&json!({"tasks":[{"id":"t1"}]})),
        &[],
        &notifier,
    )
    .unwrap();
    ctx.now = 11_799.0;
    decide_and_notify(&ctx, &Facts::partial(&snapshot()), &[], &notifier).unwrap();
    assert_eq!(recording.messages().len(), 1);
    ctx.now = 11_800.0;
    decide_and_notify(&ctx, &Facts::partial(&snapshot()), &[], &notifier).unwrap();
    assert_eq!(recording.messages().len(), 2);
    assert!(!sb.marker_present());
}

#[test]
fn caller_gone_for_thirty_minutes_then_finish_raises_for_person() {
    let (sb, mut ctx, recording, notifier) = setup();
    let mut view = json!({"tasks":[{"id":"t1","title":"Task","goal":"Task","state":"running",
        "source":"cli","origin":"external:claude-code:caller","updatedAt":9900}]});
    decide_and_notify(&ctx, &Facts::partial(&view), &[], &notifier).unwrap();
    assert!(recording.messages().is_empty());
    // Snapshot liveness facts identify the silent caller once its task settles.
    view["tasks"][0]["state"] = json!("done");
    view["tasks"][0]["liveness"] = json!({"stalled":true,"reason":"caller_decision",
        "since":10000,"waitingOn":"external:claude-code:caller"});
    ctx.now = 11_799.0;
    let before = pacer_read_model::attention::from_snapshot(&view, ctx.now);
    assert_eq!(before[0]["notify"], "all");
    decide_and_notify(&ctx, &Facts::partial(&view), &[], &notifier).unwrap();
    assert!(recording.messages().is_empty());
    ctx.now = 11_800.0;
    let raised = pacer_read_model::attention::from_snapshot(&view, ctx.now);
    assert_eq!(raised[0]["kind"], "stalled");
    assert_eq!(raised[0]["notify"], "important");
    decide_and_notify(&ctx, &Facts::partial(&view), &[], &notifier).unwrap();
    assert_eq!(recording.messages().len(), 1);
    assert_eq!(
        recording.messages()[0].title,
        "claude-code has not responded"
    );
    assert_eq!(
        ledger(&ctx)["caller_gone:external:claude-code:caller"].as_f64(),
        Some(11800.0)
    );
    assert!(!sb.marker_present());
}

#[test]
fn one_hour_snooze_hides_just_before_and_returns_at_expiry() {
    let (sb, mut ctx, recording, notifier) = setup();
    let raised = pacer_read_model::attention::from_snapshot(&snapshot(), ctx.now);
    let visible = apply_attention(&ctx, &raised).unwrap();
    change_attention(&ctx, &visible, "question:t1", Some("1h")).unwrap();
    ctx.now += 3599.0;
    assert!(apply_attention(&ctx, &raised).unwrap().is_empty());
    decide_and_notify(&ctx, &Facts::partial(&snapshot()), &[], &notifier).unwrap();
    assert!(recording.messages().is_empty());
    ctx.now += 1.0;
    assert_eq!(apply_attention(&ctx, &raised).unwrap().len(), 1);
    decide_and_notify(&ctx, &Facts::partial(&snapshot()), &[], &notifier).unwrap();
    assert_eq!(recording.messages().len(), 1);
    assert!(!sb.marker_present());
}

#[test]
fn bad_json_ledger_recovers_once_logs_once_and_keeps_ticking() {
    let (sb, mut ctx, recording, notifier) = setup();
    fsutil::write_private(&ctx.pacer_home.join("state/notified.json"), b"{bad-json").unwrap();
    let logs = RefCell::new(Vec::new());
    for _ in 0..3 {
        decide_and_notify_with_diagnostic(
            &ctx,
            &Facts::partial(&snapshot()),
            &[],
            &notifier,
            |line| logs.borrow_mut().push(line.to_owned()),
        )
        .unwrap();
        ctx.now += 1.0;
    }
    assert_eq!(
        logs.borrow().as_slice(),
        ["pacer: invalid notification ledger; starting a new ledger"]
    );
    assert_eq!(recording.messages().len(), 1);
    assert_eq!(ledger(&ctx)["question:t1:10000"].as_f64(), Some(10000.0));
    assert!(!sb.marker_present());
}

#[test]
fn active_notifier_client_receives_one_durable_entity() {
    let (sb, mut ctx, recording, notifier) = setup();
    fsutil::write_json_atomic(
        &ctx.pacer_home.join("state/clients.json"),
        &json!([
            {"client_id":"desktop-1","kind":"desktop","version":"1","notifier":true,
                "registeredAt":ctx.now,"heartbeatAt":ctx.now}
        ]),
    )
    .unwrap();
    let sent = decide_and_notify(&ctx, &Facts::partial(&snapshot()), &[], &notifier).unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["data"]["value"]["recipients"], json!(["desktop-1"]));
    assert_eq!(sent[0]["data"]["value"]["client_id"], "desktop-1");
    assert!(ctx.pacer_home.join("link/outbox.jsonl").is_file());
    assert!(recording.messages().is_empty());
    ctx.now += 1.0;
    assert!(
        decide_and_notify(&ctx, &Facts::partial(&snapshot()), &[], &notifier)
            .unwrap()
            .is_empty()
    );
    assert_eq!(ledger(&ctx)["question:t1:10000"].as_f64(), Some(10000.0));
    assert!(!sb.marker_present());
}
