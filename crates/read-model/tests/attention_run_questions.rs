#![allow(clippy::unwrap_used, clippy::expect_used)]
use pacer_foundation::Ctx;
use pacer_read_model::{attention, js::*};
use serde_json::{Value, json};
use std::collections::HashMap;

fn ctx() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let pacer = dir.path().join("pacer");
    std::fs::create_dir_all(pacer.join("state")).expect("state");
    let ctx = Ctx::with(home, pacer, HashMap::new(), 1_700_000_000.0);
    (dir, ctx)
}

fn seed_question(ctx: &Ctx, run_id: &str, q_id: &str, blocks: &str, created_at: f64, text: &str) {
    seed_question_for_asker(ctx, run_id, q_id, blocks, created_at, text, "t-ask");
}

fn seed_question_for_asker(
    ctx: &Ctx,
    run_id: &str,
    q_id: &str,
    blocks: &str,
    created_at: f64,
    text: &str,
    asker_task_id: &str,
) {
    let path = ctx.pacer_home.join("state/tasks.db");
    let db = rusqlite::Connection::open(&path).expect("open db");
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS workflow_runs(
           id TEXT PRIMARY KEY, workflow TEXT, version INTEGER, repo TEXT, brief TEXT, title TEXT,
           status TEXT, reason TEXT, loops TEXT, rev INTEGER, created_at REAL, updated_at REAL
         );
         CREATE TABLE IF NOT EXISTS workflow_questions(
           id TEXT PRIMARY KEY, run_id TEXT, step_id TEXT, attempt INTEGER, branch TEXT,
           asker_task_id TEXT, asker_kind TEXT, text TEXT, answer_type TEXT, options TEXT,
           recommended TEXT, blocks TEXT, artifact TEXT, answerer TEXT, chain TEXT,
           suggested TEXT, answer TEXT, answered_by TEXT, status TEXT, rev INTEGER,
           created_at REAL, answered_at REAL
         );",
    )
    .expect("ddl");
    db.execute(
        "INSERT OR IGNORE INTO workflow_runs(id, workflow, version, repo, brief, title, status, reason, loops, rev, created_at, updated_at)
         VALUES (?1, 't/attn', 1, '/tmp', 'B', 'Ship?', 'running', NULL, '{}', 1, ?2, ?2)",
        rusqlite::params![run_id, created_at],
    )
    .expect("run");
    db.execute(
        "INSERT INTO workflow_questions(
           id, run_id, step_id, attempt, branch, asker_task_id, asker_kind, text, answer_type,
           options, recommended, blocks, artifact, answerer, chain, suggested, answer, answered_by,
           status, rev, created_at, answered_at
         ) VALUES (?1, ?2, 'ask', 1, NULL, ?7, 'executor', ?3, 'single',
           ?4, 'a', ?5, NULL, 'person', '[]', NULL, NULL, NULL, 'open', 1, ?6, NULL)",
        rusqlite::params![
            q_id,
            run_id,
            text,
            r#"[{"value":"a"},{"value":"b"}]"#,
            blocks,
            created_at,
            asker_task_id
        ],
    )
    .expect("question");
}

/// Seed a run whose schema includes the migrated `origin` column.
fn seed_origin_question(
    ctx: &Ctx,
    run_id: &str,
    q_id: &str,
    origin: Option<&str>,
    created_at: f64,
    blocks: &str,
) {
    let path = ctx.pacer_home.join("state/tasks.db");
    let db = rusqlite::Connection::open(&path).expect("open db");
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS workflow_runs(
           id TEXT PRIMARY KEY, workflow TEXT, version INTEGER, repo TEXT, brief TEXT, title TEXT,
           status TEXT, reason TEXT, loops TEXT, rev INTEGER, created_at REAL, updated_at REAL,
           origin TEXT
         );
         CREATE TABLE IF NOT EXISTS workflow_questions(
           id TEXT PRIMARY KEY, run_id TEXT, step_id TEXT, attempt INTEGER, branch TEXT,
           asker_task_id TEXT, asker_kind TEXT, text TEXT, answer_type TEXT, options TEXT,
           recommended TEXT, blocks TEXT, artifact TEXT, answerer TEXT, chain TEXT,
           suggested TEXT, answer TEXT, answered_by TEXT, status TEXT, rev INTEGER,
           created_at REAL, answered_at REAL
         );",
    )
    .expect("ddl");
    db.execute(
        "INSERT INTO workflow_runs(id, workflow, version, repo, brief, title, status, reason, loops, rev, created_at, updated_at, origin)
         VALUES (?1, 't/attn', 1, '/tmp', 'B', 'Ship?', 'running', NULL, '{}', 1, ?2, ?2, ?3)",
        rusqlite::params![run_id, created_at, origin],
    )
    .expect("run");
    db.execute(
        "INSERT INTO workflow_questions(
           id, run_id, step_id, attempt, branch, asker_task_id, asker_kind, text, answer_type,
           options, recommended, blocks, artifact, answerer, chain, suggested, answer, answered_by,
           status, rev, created_at, answered_at
         ) VALUES (?1, ?2, 'ask', 1, NULL, 't-ask', 'executor', 'Ship?', 'single',
           NULL, 'a', ?3, NULL, 'person', '[]', NULL, NULL, NULL, 'open', 1, ?4, NULL)",
        rusqlite::params![q_id, run_id, blocks, created_at],
    )
    .expect("question");
}

#[test]
fn run_question_notify_follows_origin_and_caller_gone_window() {
    let (_dir, ctx) = ctx();
    let now = ctx.now;
    // Human-origin root: a blocking question interrupts immediately, no waitingOn.
    seed_origin_question(
        &ctx,
        "run_humanxxx",
        "q_humanxxxx",
        Some("human"),
        now - 10.0,
        "step",
    );
    // Planner-origin root, recent: stays quiet but names the external caller.
    seed_origin_question(
        &ctx,
        "run_plannerx",
        "q_plannerxx",
        Some("external:codex:sess"),
        now - 10.0,
        "step",
    );
    // Planner-origin root, older than the window: escalates with waitingOn.
    seed_origin_question(
        &ctx,
        "run_olderxxx",
        "q_olderxxxx",
        Some("external:claude-code:sess"),
        now - 1800.0,
        "step",
    );
    // Legacy NULL origin: a pre-upgrade run stays human-owned, so it interrupts
    // immediately without a waitingOn caller (the pre-change behavior).
    seed_origin_question(
        &ctx,
        "run_legacyxx",
        "q_legacyxxx",
        None,
        now - 10.0,
        "step",
    );
    // Explicit unknown:<id> origin: no human ownership and no external caller to
    // group by, so it is quiet until the caller-gone window.
    seed_origin_question(
        &ctx,
        "run_unknownx",
        "q_unknownxx",
        Some("unknown:orchestrator"),
        now - 10.0,
        "step",
    );
    seed_origin_question(
        &ctx,
        "run_unkolder",
        "q_unkolderx",
        Some("unknown:orchestrator"),
        now - 1800.0,
        "step",
    );
    // A question that unblocks nothing stays level all even for a human root.
    seed_origin_question(
        &ctx,
        "run_nothingx",
        "q_nothingxx",
        Some("human"),
        now - 10.0,
        "nothing",
    );

    let items = attention::run_question_items(&ctx).unwrap();
    let by_q = |id: &str| {
        items
            .iter()
            .find(|i| i["question"]["id"] == json!(id))
            .expect("item")
    };
    assert_eq!(text(&by_q("q_humanxxxx")["notify"]), "important");
    assert!(by_q("q_humanxxxx").get("waitingOn").is_none());
    assert_eq!(text(&by_q("q_plannerxx")["notify"]), "all");
    assert_eq!(
        text(&by_q("q_plannerxx")["waitingOn"]),
        "external:codex:sess"
    );
    assert_eq!(text(&by_q("q_olderxxxx")["notify"]), "important");
    assert_eq!(
        text(&by_q("q_olderxxxx")["waitingOn"]),
        "external:claude-code:sess"
    );
    assert_eq!(text(&by_q("q_legacyxxx")["notify"]), "important");
    assert!(by_q("q_legacyxxx").get("waitingOn").is_none());
    assert_eq!(text(&by_q("q_unknownxx")["notify"]), "all");
    assert!(by_q("q_unknownxx").get("waitingOn").is_none());
    assert_eq!(text(&by_q("q_unkolderx")["notify"]), "important");
    assert!(by_q("q_unkolderx").get("waitingOn").is_none());
    assert_eq!(text(&by_q("q_nothingxx")["notify"]), "all");
}

#[test]
fn missing_tables_yield_no_run_question_items() {
    let (_dir, ctx) = ctx();
    assert!(attention::run_question_items(&ctx).unwrap().is_empty());
}

#[test]
fn run_question_item_shape_matches_typescript() {
    let (_dir, ctx) = ctx();
    seed_question(
        &ctx,
        "run_abcdefghij",
        "q_abcdefghij",
        "step",
        1_700_000_000.0 - 10.0,
        "Ship?",
    );
    let items = attention::run_question_items(&ctx).unwrap();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(text(&item["id"]), "question:q_abcdefghij");
    assert_eq!(text(&item["kind"]), "question");
    assert_eq!(text(&item["severity"]), "blocked");
    assert_eq!(text(&item["unblocks"]), "run");
    assert_eq!(text(&item["run"]["id"]), "run_abcdefghij");
    assert_eq!(
        text(&item["run"]["letter"]),
        attention::run_attention_letter("run_abcdefghij")
    );
    assert_eq!(text(&item["run"]["priority"]), "normal");
    assert_eq!(text(&item["question"]["id"]), "q_abcdefghij");
    assert_eq!(text(&item["question"]["answerType"]), "single");
    assert_eq!(text(&item["actions"][0]["op"]), "question.answer");
    assert_eq!(text(&item["actions"][0]["label"]), "a");
    assert_eq!(text(&item["actions"][0]["params"]["answer"]), "a");
    // UI-1: title is the question; detail opens with the run title + asker cue.
    assert_eq!(text(&item["title"]), "Ship?");
    assert!(text(&item["detail"]).starts_with("Ship?."));
    assert!(text(&item["detail"]).contains("Asked by a step."));
    assert!(text(&item["detail"]).contains("Options: a / b."));
}

#[test]
fn ranking_prefers_run_over_branch_over_nothing_then_age() {
    let (_dir, ctx) = ctx();
    seed_question(
        &ctx,
        "run_aaaaaaa1",
        "q_nothingxx1",
        "nothing",
        1_699_999_970.0,
        "Info",
    );
    seed_question(
        &ctx,
        "run_aaaaaaa2",
        "q_branchxxx2",
        "branch",
        1_699_999_990.0,
        "Branch",
    );
    seed_question(
        &ctx,
        "run_aaaaaaa3",
        "q_runxxxxxx3",
        "step",
        1_699_999_995.0,
        "Run",
    );
    seed_question(
        &ctx,
        "run_aaaaaaa4",
        "q_olderrunx4",
        "step",
        1_699_999_980.0,
        "Older",
    );
    let ids: Vec<String> = attention::run_question_items(&ctx)
        .unwrap()
        .into_iter()
        .map(|i| text(&i["id"]).to_string())
        .collect();
    assert_eq!(
        ids,
        vec![
            "question:q_olderrunx4",
            "question:q_runxxxxxx3",
            "question:q_branchxxx2",
            "question:q_nothingxx1",
        ]
    );
}

#[test]
fn letter_matches_resolve_run_letters() {
    // Lone letterless id → "A" (same as TS resolveRunLetters / attentionLetterForRun).
    assert_eq!(attention::run_attention_letter("run_abcdefghij"), "A");
}

#[test]
fn wire_json_is_stable() {
    let (_dir, ctx) = ctx();
    seed_question(
        &ctx,
        "run_abcdefghij",
        "q_abcdefghij",
        "step",
        1_699_999_990.0,
        "Ship?",
    );
    let item = &attention::run_question_items(&ctx).unwrap()[0];
    let wire = stringify(item);
    let parsed: Value = serde_json::from_str(&wire).expect("parse");
    assert_eq!(&parsed, item);
}

#[test]
fn r2_i3_suppresses_ordinary_question_item_for_open_structured_asker() {
    let (_dir, ctx) = ctx();
    seed_question_for_asker(
        &ctx,
        "run_abcdefghij",
        "q_abcdefghij",
        "step",
        1_700_000_000.0 - 10.0,
        "Ship?",
        "t-ask",
    );
    let asker = json!({
        "id":"t-ask","title":"Asker","state":"needs_input","rev":1,"updatedAt":1_700_000_000.0,
        "executor":"codex","question":{"text":"Ship?","at":1_700_000_000.0 - 10.0}
    });
    let other = json!({
        "id":"t-other","title":"Other","state":"needs_input","rev":1,"updatedAt":1_700_000_000.0,
        "executor":"codex","question":{"text":"plain?","at":1_700_000_000.0 - 5.0}
    });
    let items = attention::raised(
        &ctx,
        &[asker, other],
        &[],
        &[],
        &json!({"items":[]}),
        &Value::Null,
        false,
    )
    .unwrap();
    let ids: Vec<&str> = items.iter().map(|i| text(&i["id"])).collect();
    assert!(
        ids.contains(&"question:q_abcdefghij"),
        "structured run question present: {ids:?}"
    );
    assert!(
        !ids.contains(&"question:t-ask"),
        "ordinary asker item suppressed: {ids:?}"
    );
    assert!(
        ids.contains(&"question:t-other"),
        "unrelated ordinary item kept: {ids:?}"
    );
}

#[test]
fn i4_blocks_nothing_orchestrator_does_not_suppress_ordinary_item() {
    let (_dir, ctx) = ctx();
    let path = ctx.pacer_home.join("state/tasks.db");
    let db = rusqlite::Connection::open(&path).expect("open db");
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS workflow_runs(
           id TEXT PRIMARY KEY, workflow TEXT, version INTEGER, repo TEXT, brief TEXT, title TEXT,
           status TEXT, reason TEXT, loops TEXT, rev INTEGER, created_at REAL, updated_at REAL
         );
         CREATE TABLE IF NOT EXISTS workflow_questions(
           id TEXT PRIMARY KEY, run_id TEXT, step_id TEXT, attempt INTEGER, branch TEXT,
           asker_task_id TEXT, asker_kind TEXT, text TEXT, answer_type TEXT, options TEXT,
           recommended TEXT, blocks TEXT, artifact TEXT, answerer TEXT, chain TEXT,
           suggested TEXT, answer TEXT, answered_by TEXT, status TEXT, rev INTEGER,
           created_at REAL, answered_at REAL
         );",
    )
    .expect("ddl");
    db.execute(
        "INSERT INTO workflow_runs(id, workflow, version, repo, brief, title, status, reason, loops, rev, created_at, updated_at)
         VALUES ('run_nothingxx', 't/attn', 1, '/tmp', 'B', 'Info', 'running', NULL, '{}', 1, 1.0, 1.0)",
        [],
    )
    .expect("run");
    db.execute(
        "INSERT INTO workflow_questions(
           id, run_id, step_id, attempt, branch, asker_task_id, asker_kind, text, answer_type,
           options, recommended, blocks, artifact, answerer, chain, suggested, answer, answered_by,
           status, rev, created_at, answered_at
         ) VALUES ('q_nothingxxx', 'run_nothingxx', 'info', 1, NULL, 't-ask', 'executor', 'FYI', 'text',
           NULL, NULL, 'nothing', NULL, 'orchestrator', '[]', NULL, NULL, NULL, 'open', 1, 1.0, NULL)",
        [],
    )
    .expect("question");
    let asker = json!({
        "id":"t-ask","title":"Asker","state":"needs_input","rev":1,"updatedAt":1_700_000_000.0,
        "executor":"codex","question":{"text":"which db?","at":1_700_000_000.0 - 5.0}
    });
    let items = attention::raised(
        &ctx,
        &[asker],
        &[],
        &[],
        &json!({"items":[]}),
        &Value::Null,
        false,
    )
    .unwrap();
    let ids: Vec<&str> = items.iter().map(|i| text(&i["id"])).collect();
    assert!(
        ids.contains(&"question:t-ask"),
        "ordinary item kept when only blocks:nothing orchestrator question: {ids:?}"
    );
    assert!(
        !ids.iter().any(|id| id.starts_with("question:q_")),
        "orchestrator question must not raise a person attention item: {ids:?}"
    );
}

#[test]
fn r2_i3_mixed_run_branch_ordinary_sort_is_total_order() {
    let mut items = vec![
        json!({
            "id":"question:run_a","kind":"question","severity":"blocked","since":10.0,
            "unblocks":"run","run":{"priority":"normal"}
        }),
        json!({
            "id":"question:run_b","kind":"question","severity":"blocked","since":1.0,
            "unblocks":"branch","run":{"priority":"normal"}
        }),
        json!({
            "id":"question:t-ordinary","kind":"question","severity":"blocked","since":5.0,
            "taskId":"t-ordinary"
        }),
    ];
    attention::sort(&mut items);
    let ids: Vec<&str> = items.iter().map(|i| text(&i["id"])).collect();
    assert_eq!(
        ids,
        vec!["question:run_a", "question:run_b", "question:t-ordinary",]
    );
    let mut again = items.clone();
    attention::sort(&mut again);
    assert_eq!(again, items);
}

/// Mirrors TS: only the attempt the publishing backstop opened offers Stop run.
#[test]
fn a_publish_hold_question_also_offers_stop_run() {
    let (_dir, ctx) = ctx();
    let now = ctx.now;
    seed_question(
        &ctx,
        "run_heldxxxxx",
        "q_heldxxxxxx",
        "step",
        now - 10.0,
        "Ship?",
    );
    seed_question(
        &ctx,
        "run_plainxxxx",
        "q_plainxxxxx",
        "step",
        now - 5.0,
        "Ship?",
    );
    let db = rusqlite::Connection::open(ctx.pacer_home.join("state/tasks.db")).expect("open db");
    db.execute_batch(
        "UPDATE workflow_questions SET asker_kind = 'human_step', answer_type = 'approve_revise', options = NULL;
         CREATE TABLE workflow_steps(run_id TEXT, step_id TEXT, attempt INTEGER, \"trigger\" TEXT);
         INSERT INTO workflow_steps VALUES ('run_heldxxxxx', 'ask', 1, 'publish-hold:run_heldxxxxx/ask#1');
         INSERT INTO workflow_steps VALUES ('run_plainxxxx', 'ask', 1, NULL);",
    )
    .expect("steps");
    let items = attention::run_question_items(&ctx).unwrap();
    let actions = |q: &str| {
        items
            .iter()
            .find(|i| i["question"]["id"] == json!(q))
            .expect("item")["actions"]
            .as_array()
            .expect("actions")
            .clone()
    };
    assert_eq!(actions("q_plainxxxxx").len(), 1);
    let held = actions("q_heldxxxxxx");
    assert_eq!(held.len(), 2);
    assert_eq!(
        serde_json::to_string(&held[1]).expect("json"),
        r#"{"label":"Stop run","op":"run.stop","params":{"id":"run_heldxxxxx","expect_rev":1},"style":"danger","confirm":"Stop run \"Ship?\"?"}"#
    );
}

/// Stop run on a held choose child targets the root (mirrors TS).
#[test]
fn a_publish_hold_on_a_chosen_child_stops_the_root() {
    let (_dir, ctx) = ctx();
    let now = ctx.now;
    seed_question(
        &ctx,
        "run_childxxxxx",
        "q_childxxxxx",
        "step",
        now - 10.0,
        "Publishing did not happen, so this run cannot finish. Ship?",
    );
    let db = rusqlite::Connection::open(ctx.pacer_home.join("state/tasks.db")).expect("open db");
    db.execute_batch(
        "ALTER TABLE workflow_runs ADD COLUMN parent_run_id TEXT;
         UPDATE workflow_runs SET parent_run_id = 'run_rootxxxxxx' WHERE id = 'run_childxxxxx';
         INSERT OR IGNORE INTO workflow_runs(id, workflow, version, repo, brief, title, status, reason, loops, rev, created_at, updated_at)
         VALUES ('run_rootxxxxxx', 't/router', 1, '/tmp', 'B', 'Route', 'waiting', NULL, '{}', 3, 1, 1);
         UPDATE workflow_questions SET asker_kind = 'human_step', answer_type = 'approve_revise', options = NULL;
         CREATE TABLE IF NOT EXISTS workflow_steps(run_id TEXT, step_id TEXT, attempt INTEGER, \"trigger\" TEXT);
         INSERT INTO workflow_steps VALUES ('run_childxxxxx', 'ask', 1, 'publish-hold:run_childxxxxx/ask#1');",
    )
    .expect("child hold");
    let items = attention::run_question_items(&ctx).unwrap();
    let held = items
        .iter()
        .find(|i| i["question"]["id"] == json!("q_childxxxxx"))
        .expect("item")["actions"]
        .as_array()
        .expect("actions")
        .clone();
    assert_eq!(held.len(), 2);
    assert_eq!(
        serde_json::to_string(&held[1]).expect("json"),
        r#"{"label":"Stop run","op":"run.stop","params":{"id":"run_rootxxxxxx","expect_rev":3},"style":"danger","confirm":"Stop run \"Route\"? This also ends its chosen workflow \"Ship?\"."}"#
    );
}

#[test]
fn locked_workflow_read_fails_presentation_instead_of_showing_ordinary_question() {
    let (_dir, ctx) = ctx();
    seed_question(
        &ctx,
        "run_abcdefghij",
        "q_abcdefghij",
        "step",
        ctx.now - 10.0,
        "Ship?",
    );
    let tasks = [
        json!({"id":"t-ask","title":"Asker","state":"needs_input","rev":1,
        "updatedAt":ctx.now,"executor":"codex","question":{"text":"Ship?","at":ctx.now - 10.0}}),
    ];
    let setup = json!({"items":[]});
    let raised = || attention::raised(&ctx, &tasks, &[], &[], &setup, &Value::Null, false);
    let visible = || attention::derive(&ctx, &tasks, &[], &[], &setup, &Value::Null, false);
    let items = raised().unwrap();
    assert!(items.iter().any(|i| i["id"] == "question:q_abcdefghij"));
    assert!(!items.iter().any(|i| i["id"] == "question:t-ask"));

    let db = rusqlite::Connection::open(ctx.pacer_home.join("state/tasks.db")).unwrap();
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    for result in [raised(), visible()] {
        assert!(
            matches!(result, Err(pacer_read_model::Error::Sql(rusqlite::Error::SqliteFailure(ref e, _)))
            if e.code == rusqlite::ErrorCode::DatabaseBusy),
            "{result:?}"
        );
    }
    db.execute_batch("ROLLBACK").unwrap();
    assert_eq!(raised().unwrap(), items);
    assert!(
        visible()
            .unwrap()
            .iter()
            .any(|i| i["id"] == "question:q_abcdefghij")
    );
}

#[test]
fn snapshot_propagates_failed_workflow_query_with_open_person_question() {
    use pacer_read_model::{Probes, ReadModel, SnapshotInput, StatusInput};
    let (_dir, ctx) = ctx();
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
    store
        .insert(
            &json!({"id":"t-20261114-000000-abcd","title":"Asker","state":"needs_input","rev":1,
        "createdAt":ctx.now - 10.0,"executor":"codex","attempts":[],
        "brief":{"goal":"Ship?","repo":"/tmp/repo"},
        "repo":{"key":"fixture","path":"/tmp/repo","label":"fixture"},
        "question":{"text":"Ship?","at":ctx.now - 10.0}}),
            ctx.now,
        )
        .unwrap();
    seed_question_for_asker(
        &ctx,
        "run_abcdefghij",
        "q_abcdefghij",
        "step",
        ctx.now - 10.0,
        "Ship?",
        "t-20261114-000000-abcd",
    );
    let cases: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/read-model/rust-cases.json"
    ))
    .unwrap();
    let input = &cases[0]["input"];
    let probes = Probes {
        setup: input["setup"].clone(),
        policy: input["policy"].clone(),
        machine: input["machine"].clone(),
        service: input["service"].clone(),
        desktop_updates: vec![],
        service_installed: false,
        can_pair: false,
        sessions: Default::default(),
    };
    let mut model = ReadModel::new();
    let mut snapshot = || {
        model.snapshot(
            &ctx,
            SnapshotInput::new(&probes, StatusInput::Provided(input["status"].clone())),
            chrono_tz::UTC,
            &|_| false,
        )
    };
    let complete = snapshot().unwrap();
    let items = complete.snapshot["attention"].as_array().unwrap();
    assert!(
        complete.snapshot["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "t-20261114-000000-abcd")
    );
    assert!(items.iter().any(|i| i["id"] == "question:q_abcdefghij"));
    assert!(
        !items
            .iter()
            .any(|i| i["id"] == "question:t-20261114-000000-abcd")
    );
    let db = rusqlite::Connection::open(ctx.pacer_home.join("state/tasks.db")).unwrap();
    // The workflow adapter's ORDER BY rowid fails, while task reads and the
    // persisted open person question remain intact and independently readable.
    db.execute_batch("CREATE TABLE workflow_decisions(id TEXT PRIMARY KEY) WITHOUT ROWID")
        .unwrap();
    let error = snapshot()
        .err()
        .expect("failed workflow read must fail the snapshot");
    assert!(
        matches!(error, pacer_read_model::Error::Sql(_)),
        "{error:?}"
    );
    assert!(error.to_string().contains("rowid"), "{error}");
    db.execute_batch("DROP TABLE workflow_decisions").unwrap();
    assert_eq!(
        snapshot().unwrap().snapshot["attention"],
        complete.snapshot["attention"]
    );
}
