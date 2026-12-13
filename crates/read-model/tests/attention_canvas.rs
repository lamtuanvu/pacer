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
    attention::raised(ctx, &[], &[], &[], &none, &Value::Null, false).unwrap()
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
         CREATE TABLE canvas_batches(id TEXT, project_id TEXT, view TEXT, thread_ids TEXT, state TEXT, at REAL, target TEXT, handed_to TEXT, handed_at REAL);
         CREATE TABLE canvas_attachments(project_id TEXT, view TEXT, lease TEXT, task_id TEXT);
         CREATE TABLE tasks(id TEXT, state TEXT, record TEXT);
         INSERT INTO canvas_projects VALUES('cnv_a', 'Site');
         INSERT INTO canvas_threads VALUES
           ('t1','queued','open','b1'),('t2','queued','addressed','b2'),('t3','draft','open','b1'),
           ('t4','delivered','open','b4'),('t5','queued','resolved','b3');
         INSERT INTO canvas_batches VALUES
           ('b1','cnv_a','base','[\"t1\",\"t3\"]','queued',{NOW},NULL,NULL,NULL),
           ('b2','cnv_a','base','[\"t2\"]','queued',{NOW},NULL,NULL,NULL),
           ('b3','cnv_a','task:t-1','[\"t5\"]','queued',{NOW},NULL,NULL,NULL),
           ('b4','cnv_a','checkout:x','[\"t4\"]','delivered',{NOW},NULL,NULL,NULL);"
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
    // Handed to the view's holder: 1800 s from the hand-over, while it holds the view.
    db.execute_batch(&format!(
        "INSERT INTO canvas_attachments VALUES('cnv_a','base','cat_1',NULL);
         UPDATE canvas_batches SET handed_to='cat_1', handed_at={NOW}+100;"
    ))
    .expect("hand over");
    ctx.now = NOW + 1899.0;
    assert!(items(&ctx).is_empty());
    ctx.now = NOW + 1900.0;
    let handed = items(&ctx);
    assert_eq!(handed[0]["title"], "Design comments are not confirmed yet");
    assert_eq!(
        handed[0]["detail"],
        "The agent has not confirmed 2 comments on “Site” yet."
    );
    ctx.now = NOW + 600.0;
    // A task: only in the attempt that took the comments, while it is queued or running.
    db.execute("UPDATE canvas_attachments SET task_id='t-1'", [])
        .expect("task holder");
    assert_eq!(items(&ctx), held, "no such task");
    for (state, started, lapsed) in [
        ("running", 50.0, false),
        ("queued", 100.0, false),
        ("running", 101.0, true),
        ("done", 50.0, true),
    ] {
        db.execute_batch(&format!(
            "DELETE FROM tasks; INSERT INTO tasks VALUES('t-1','{state}',json_object('attemptStartedAt',{NOW}+{started}));"
        ))
        .expect("task");
        assert_eq!(!items(&ctx).is_empty(), lapsed, "{state} {started}");
    }
    // A question the person has not answered holds it too.
    for (record, lapsed) in [
        (r#"{"question":{"text":"?"}}"#, false),
        (r#"{"question":{"text":"?","answer":"a"}}"#, true),
        (r#"{"question":{"text":"?"},"retriedBy":"t-2"}"#, true),
        (r#"{"question":{"text":"?"},"dismissed":true}"#, true),
        ("{}", true),
    ] {
        db.execute("UPDATE tasks SET state='needs_input', record=?1", [record])
            .expect("question");
        assert_eq!(!items(&ctx).is_empty(), lapsed, "{record}");
    }
    db.execute("DELETE FROM canvas_attachments", [])
        .expect("detach");
    assert_eq!(items(&ctx), held);
    // The project's name is an agent's: one short line.
    let name = format!("  A\u{1b}[31m\n\u{202e}B {}", "x".repeat(200_000));
    db.execute("UPDATE canvas_projects SET name=?1", [&name])
        .expect("name");
    assert_eq!(
        items(&ctx)[0]["detail"],
        format!(
            "The agent has not picked up 2 comments on “A [31m B {}” yet. pacer keeps trying.",
            "x".repeat(71)
        )
    );
    db.execute("UPDATE canvas_batches SET state='delivered'", [])
        .expect("deliver");
    assert!(items(&ctx).is_empty());
}
