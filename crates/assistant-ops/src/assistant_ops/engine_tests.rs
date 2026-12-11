#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The engine with a stand-in backend: one turn, its tool item, its stored journal, a cancel, and the slot.
use super::super::backend::BoxFuture;
use super::*;
use std::sync::atomic::AtomicUsize;

fn ctx(dir: &std::path::Path) -> Ctx {
    Ctx::with(
        dir.to_path_buf(),
        dir.to_path_buf(),
        HashMap::new(),
        pacer_foundation::ctx::unix_now(),
    )
}

/// An endpoint account chosen for the assistant, its key read from an environment variable.
fn set_up(ctx: &Ctx) {
    std::fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "accounts:\n  claude: {kind: claude}\n  ep: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: \"http://127.0.0.1:9/v1\", key: none, models: [{id: m1, name: Model One, context: 1000, output: 100, tools: true}]}}\nplanner: claude-code#claude\nrunners: {}\nrouting: [{default: [claude-code#claude]}]\n",
    )
    .unwrap();
    with_db(ctx, |db| {
        db.execute("INSERT OR REPLACE INTO assistant_settings(id,account,backend,limits,retention,rev) VALUES(1,'ep','pacer','{}','{}',1)", [])?;
        Ok(())
    })
    .unwrap();
}

/// A backend that calls `budget` once, streams text, and answers; or waits to be cancelled.
struct Stub {
    hang: bool,
    calls: AtomicUsize,
}

impl Backend for Stub {
    fn needs_grant(&self) -> bool {
        false
    }
    fn reports_context(&self) -> bool {
        false
    }
    fn reply<'a>(
        &'a self,
        _ctx: &'a Ctx,
        call: Call,
        io: Arc<dyn TurnIo>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Outcome, CoreError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if self.hang {
                cancel.cancelled().await;
                return Err(CoreError::new(Code::Conflict, "Cancelled."));
            }
            assert!(call.tools && call.grant.is_none());
            let out = io.tool("budget", json!({})).await.unwrap();
            assert!(out.starts_with("<data tool=\"budget\">"));
            io.delta(Delta::Text, "All ");
            io.delta(Delta::Text, "fine.");
            Ok(Outcome {
                message: "All fine.".into(),
                input: 12,
                output: 4,
                coverage: "measured".into(),
                ..Outcome::default()
            })
        })
    }
}

struct Budget;
impl ReadOps for Budget {
    fn read<'a>(&'a self, _ctx: &'a Ctx, _op: &'a str, _params: Value) -> OpFuture<'a> {
        Box::pin(async { Ok(json!({"mode": "normal", "accounts": []})) })
    }
}

async fn wait_done(turn_id: &str) -> Vec<Value> {
    let sub = subscribe(turn_id).unwrap();
    let mut frames = sub.replay;
    if let Some(mut rest) = sub.rest {
        while let Some(frame) = tokio::time::timeout(Duration::from_secs(10), rest.recv())
            .await
            .unwrap()
        {
            frames.push(frame);
        }
    }
    frames
}

// One test drives both cases: the runtime and the slots are process-wide.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_streams_runs_its_tool_stores_its_journal_and_a_cancel_stops_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    set_up(&ctx);
    let stub = Arc::new(Stub {
        hang: false,
        calls: AtomicUsize::new(0),
    });
    install(Runtime {
        reads: Arc::new(Budget),
        cards: Arc::new(StoreCards),
        pacer: stub.clone(),
        executor: None,
    });
    let ask =
        json!({"text": "  How is my budget?  ", "scope": {"kind": "dispatch"}, "requestId": "r1"});
    let started = assistant_ask(&ctx, ask.clone()).await.unwrap();
    // The same request id gets the same turn, and no second call.
    assert_eq!(assistant_ask(&ctx, ask).await.unwrap(), started);
    let turn_id = started["turnId"].as_str().unwrap().to_owned();
    let frames = wait_done(&turn_id).await;
    let text: String = frames.iter().filter_map(|f| f["delta"].as_str()).collect();
    assert_eq!(text, "All fine.");
    assert_eq!(frames.last().unwrap()["done"], json!({"state": "done"}));
    assert_eq!(stub.calls.load(Ordering::SeqCst), 1);
    let view = with_db(&ctx, |db| store::turn(db, &turn_id))
        .unwrap()
        .unwrap();
    assert_eq!(view["state"], "done");
    assert_eq!(view["answer"], "All fine.");
    assert_eq!(view["usage"]["input"], 12);
    let kinds: Vec<_> = view["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["kind"].clone(), i["state"].clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            (json!("question"), Value::Null),
            (json!("tool"), json!("done")),
            (json!("answer"), json!("done"))
        ]
    );
    // The tools closed with the turn.
    assert!(turn_tools::find(&ctx, &turn_id).is_none());

    // A turn that hangs is cancelled at once, and a second ask meanwhile is refused.
    install(Runtime {
        reads: Arc::new(Budget),
        cards: Arc::new(StoreCards),
        pacer: Arc::new(Stub {
            hang: true,
            calls: AtomicUsize::new(0),
        }),
        executor: None,
    });
    let ask = json!({"text": "again", "scope": {"kind": "dispatch"}, "requestId": "r2", "conversationId": started["conversationId"]});
    let second = assistant_ask(&ctx, ask).await.unwrap();
    let busy = assistant_ask(
        &ctx,
        json!({"text": "third", "scope": {"kind": "dispatch"}, "requestId": "r3"}),
    )
    .await
    .unwrap_err();
    assert_eq!(busy.code, Code::Conflict);
    let turn_id = second["turnId"].as_str().unwrap().to_owned();
    // Wait until the backend call runs.
    for _ in 0..200 {
        if live::get(&turn_id)
            .is_some_and(|l| l.subscribe().replay.iter().any(|f| f["status"] == THINKING))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let at = Instant::now();
    let cancelled = assistant_cancel(&ctx, json!({"turnId": turn_id}))
        .await
        .unwrap();
    assert_eq!(cancelled, json!({"cancelled": true}));
    let frames = wait_done(&turn_id).await;
    assert!(at.elapsed() < Duration::from_secs(2));
    assert_eq!(frames.last().unwrap()["done"]["state"], "cancelled");
    let view = with_db(&ctx, |db| store::turn(db, &turn_id))
        .unwrap()
        .unwrap();
    assert_eq!(view["state"], "cancelled");
    assert!(!owns(&ctx, "turn-unknown"));
    assert_eq!(
        assistant_cancel(&ctx, json!({"turnId": turn_id}))
            .await
            .unwrap(),
        json!({"cancelled": false})
    );
}

#[test]
fn tokens_count_utf16_quarters_and_figures_are_sane() {
    assert_eq!(approx_tokens("abcde"), 2);
    assert_eq!(approx_tokens("😀"), 1);
    assert_eq!(context_figure(150.4, 100.0), Some((100, 100)));
    assert_eq!(context_figure(-1.0, 100.0), None);
    assert_eq!(context_figure(1.0, f64::NAN), None);
    assert_eq!(encode_component("t-1 /x"), "t-1%20%2Fx");
}

#[test]
fn the_system_text_names_the_day_and_the_scope() {
    let text = system_text(0.0, &Scope::Dispatch { days: 7.0 });
    assert!(
        text.ends_with("Today is 1970-01-01. Scope: dispatch, last 7 days."),
        "{text}"
    );
}
