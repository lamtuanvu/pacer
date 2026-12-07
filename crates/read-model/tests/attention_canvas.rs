#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Undelivered canvas comments (`src/canvas/attention.ts`). Byte parity with TypeScript is in
//! test/read-model-rust-parity.test.ts.
use pacer_foundation::Ctx;
use pacer_read_model::attention;
use serde_json::{Value, json};
use std::collections::HashMap;

const NOW: f64 = 1_700_000_000.0;

fn items(ctx: &Ctx) -> Vec<Value> {
    let none = json!({"items":[]});
    attention::raised(ctx, &[], &[], &[], &none, &Value::Null, false)
}

#[test]
fn a_view_with_comments_queued_for_300_seconds_raises_one_item() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pacer = dir.path().join("pacer");
    std::fs::create_dir_all(pacer.join("state")).expect("state");
    let mut ctx = Ctx::with(dir.path().join("home"), pacer, HashMap::new(), NOW);
    assert!(items(&ctx).is_empty(), "no store");
    let db = rusqlite::Connection::open(ctx.pacer_home.join("state/tasks.db")).expect("db");
    assert!(items(&ctx).is_empty(), "no canvas tables");
    db.execute_batch(&format!(
        "CREATE TABLE canvas_projects(id TEXT, name TEXT);
         CREATE TABLE canvas_threads(id TEXT, delivery TEXT, state TEXT, batch_id TEXT);
         CREATE TABLE canvas_batches(id TEXT, project_id TEXT, view TEXT, thread_ids TEXT, state TEXT, at REAL, target TEXT);
         INSERT INTO canvas_projects VALUES('cnv_a', 'Site');
         INSERT INTO canvas_threads VALUES
           ('t1','queued','open','b1'),('t2','queued','addressed','b2'),('t3','draft','open','b1'),
           ('t4','delivered','open','b4'),('t5','queued','resolved','b3');
         INSERT INTO canvas_batches VALUES
           ('b1','cnv_a','base','[\"t1\",\"t3\"]','queued',{NOW},NULL),
           ('b2','cnv_a','base','[\"t2\"]','queued',{NOW},NULL),
           ('b3','cnv_a','task:t-1','[\"t5\"]','queued',{NOW},NULL),
           ('b4','cnv_a','checkout:x','[\"t4\"]','delivered',{NOW},NULL);"
    ))
    .expect("seed");

    ctx.now = NOW + 299.0;
    assert!(items(&ctx).is_empty());
    for later in [300.0, 600.0] {
        ctx.now = NOW + later;
        assert_eq!(
            items(&ctx),
            vec![json!({
                "id":"canvas_delivery:cnv_a/base","kind":"canvas_delivery","severity":"problem","repo":null,
                "title":"Design comments are not delivered",
                "detail":"2 comments on “Site” did not reach an agent. pacer keeps trying.",
                "raisedAt":1_700_000_000,"since":1_700_000_000,
                "actions":[{"label":"Open canvas","op":"ui.open","params":{"view":"canvas","id":"cnv_a"}}],
                "notify":"important"
            })]
        );
    }
    db.execute(
        "UPDATE canvas_batches SET target='task:t-1' WHERE id='b1'",
        [],
    )
    .expect("holder");
    let held = items(&ctx);
    assert_eq!(held[0]["title"], "Design comments are not picked up yet");
    assert_eq!(
        held[0]["detail"],
        "The agent has not picked up 2 comments on “Site” yet. pacer keeps trying."
    );
    db.execute("UPDATE canvas_batches SET state='delivered'", [])
        .expect("deliver");
    assert!(items(&ctx).is_empty());
}
