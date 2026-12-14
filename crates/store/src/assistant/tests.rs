#![allow(clippy::unwrap_used)]
use super::*;

fn open() -> (tempfile::TempDir, TaskStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskStore::open(dir.path()).unwrap();
    (dir, store)
}

fn seed(db: &Connection) {
    db.execute_batch(
        "INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('c-old','Old',1.0,100.0),('c-new','New',2.0,300.5),('c-mid','Mid',3.0,200.0);
         INSERT INTO assistant_turns(id,conversation_id,seq,at,question,answer,state,error,account,scope,cards,citations) VALUES
           ('t-1','c-new',1,300.5,'q','a','done',NULL,'ep','{\"kind\":\"task\",\"id\":\"x\"}','[{\"id\":\"k\",\"b\":1,\"2\":0,\"1\":0,\"result\":\"r\"}]','[]'),
           ('t-2','c-new',2,301.0,'q2',NULL,'running',NULL,'cli','{\"kind\":\"dispatch\",\"days\":7}','[]','[]');
         INSERT INTO assistant_usage VALUES('t-1','c-new',300.5,'ep',10,20,5,NULL,'measured'),('t-gone','c-x',400.0,NULL,1,2,NULL,NULL,'unknown');",
    )
    .unwrap();
}

#[test]
fn settings_default_parse_and_guard_revisions() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    let defaults = read_settings(db).unwrap().unwrap();
    assert_eq!(
        defaults.to_json().to_string(),
        r#"{"runner":null,"account":null,"backend":"pacer","model":null,"limits":{"maxInputTokens":32000,"maxOutputTokens":8000,"maxToolRounds":6,"turnsPerDay":50,"deadlineMs":120000},"retention":{"days":30,"conversations":200},"rev":1}"#
    );
    assert!(matches!(
        write_settings(
            db,
            SettingsChange {
                expect_rev: 2,
                ..Default::default()
            }
        )
        .unwrap(),
        SettingsWrite::Conflict(1)
    ));
    let SettingsWrite::Saved(saved) = write_settings(
        db,
        SettingsChange {
            runner: Some(Some("r".into())),
            account: Some(Some("ep".into())),
            retention: Some(vec![Some(7), Some(9)]),
            expect_rev: 1,
            ..Default::default()
        },
    )
    .unwrap() else {
        panic!("not saved")
    };
    assert_eq!(saved.rev, 2);
    assert_eq!(read_settings(db).unwrap().unwrap(), saved);
    let stored: String = db
        .query_row("SELECT retention FROM assistant_settings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, r#"{"days":7,"conversations":9}"#);
    // Missing keys take defaults, unknown keys drop and integral floats pass; anything else is TypeScript's error.
    db.execute(
        "UPDATE assistant_settings SET limits='{\"turnsPerDay\":5.0,\"x\":1}'",
        [],
    )
    .unwrap();
    assert_eq!(read_settings(db).unwrap().unwrap().limit("turnsPerDay"), 5);
    for bad in [
        "{\"turnsPerDay\":0}",
        "{\"turnsPerDay\":null}",
        "{\"turnsPerDay\":1.5}",
        "[]",
        "x",
    ] {
        db.execute("UPDATE assistant_settings SET limits=?", [bad])
            .unwrap();
        assert!(read_settings(db).unwrap().is_none(), "{bad}");
        assert!(matches!(
            write_settings(
                db,
                SettingsChange {
                    expect_rev: 2,
                    ..Default::default()
                }
            )
            .unwrap(),
            SettingsWrite::Unusable
        ));
    }
}

#[test]
fn a_partial_save_keeps_the_rest_and_a_model_stays_where_it_was_chosen() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    let save = |change: SettingsChange| match write_settings(db, change).unwrap() {
        SettingsWrite::Saved(saved) => saved,
        _ => panic!("not saved"),
    };
    let on = |account: &str, expect_rev| SettingsChange {
        account: Some(Some(account.into())),
        expect_rev,
        ..Default::default()
    };
    let first = save(SettingsChange {
        limits: Some(vec![None, None, Some(2), Some(7), None]),
        retention: Some(vec![Some(9), None]),
        model: Some(Some("m1".into())),
        ..on("ep", 1)
    });
    assert_eq!(first.limits, vec![32_000, 8_000, 2, 7, 120_000]);
    let second = save(SettingsChange {
        limits: Some(vec![None, None, None, Some(8), None]),
        retention: Some(vec![None, Some(5)]),
        ..on("ep", 2)
    });
    assert_eq!(second.limits, vec![32_000, 8_000, 2, 8, 120_000]);
    assert_eq!(second.retention, vec![9, 5]);
    assert_eq!(second.model.as_deref(), Some("m1"));
    assert_eq!(read_settings(db).unwrap().unwrap(), second);
    let cleared = save(SettingsChange {
        model: Some(None),
        ..on("ep", 3)
    });
    assert_eq!(cleared.model, None);
    let again = save(SettingsChange {
        model: Some(Some("m1".into())),
        ..on("ep", 4)
    });
    assert_eq!(again.model.as_deref(), Some("m1"));
    // What a save does not name stays; a runner stays only with its account.
    let runner = save(SettingsChange {
        runner: Some(Some("r".into())),
        model: Some(Some("m1".into())),
        expect_rev: 5,
        ..Default::default()
    });
    let limit = save(SettingsChange {
        limits: Some(vec![None, None, None, Some(9), None]),
        expect_rev: 6,
        ..Default::default()
    });
    for saved in [runner, limit] {
        assert_eq!(saved.account.as_deref(), Some("ep"));
        assert_eq!(saved.runner.as_deref(), Some("r"));
        assert_eq!(saved.model.as_deref(), Some("m1"));
    }
    let other = save(on("other", 7));
    assert_eq!((other.model, other.runner), (None, None));
}

#[test]
fn history_reads_retention_and_deletes_match_typescript() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    seed(db);
    let page = conversations(db, 9_007_199_254_740_991.0, 2).unwrap();
    assert_eq!(
        Value::Array(page).to_string(),
        r#"[{"id":"c-new","title":"New","updatedAt":300.5,"turns":2,"account":"cli","backend":null,"running":true},{"id":"c-mid","title":"Mid","updatedAt":200,"turns":0,"account":null,"backend":null,"running":false}]"#
    );
    let turns = conversation_turns(db, "c-new").unwrap().unwrap();
    assert_eq!(
        turns[0].to_string(),
        r#"{"id":"t-1","conversationId":"c-new","at":300.5,"question":"q","answer":"a","state":"done","error":null,"account":"ep","usage":{"input":10,"output":20,"coverage":"measured","cacheRead":5},"cards":[{"1":0,"2":0,"id":"k","b":1,"result":"r"}],"citations":[],"scope":{"kind":"task","id":"x"},"items":[{"id":"t-1:q","turnId":"t-1","seq":1,"rev":1,"kind":"question","text":"q"},{"id":"t-1:a","turnId":"t-1","seq":2,"rev":1,"kind":"answer","text":"a","state":"done"}]}"#
    );
    assert_eq!(turns[1]["usage"], Value::Null);
    assert!(conversation_turns(db, "nope").unwrap().is_none());
    assert_eq!(turn(db, "t-2").unwrap().unwrap()["state"], "running");
    assert!(turn(db, "nope").unwrap().is_none());
    assert_eq!(
        usage_since(db, 300.5).unwrap(),
        [json!(2), json!(11), json!(22)]
    );
    assert_eq!(
        usage_since(db, 1e9).unwrap(),
        [json!(0), json!(0), json!(0)]
    );
    // Older than 1 day at now=86_550 removes c-old (100); a cap of 1 also drops c-mid.
    assert_eq!(enforce_retention(db, 86_550.0, 1, 1).unwrap(), 2);
    assert_eq!(delete_conversations(db, Some("c-old")).unwrap(), None);
    assert_eq!(delete_conversations(db, Some("c-new")).unwrap(), Some(1));
    let usage: i64 = db
        .query_row("SELECT COUNT(*) FROM assistant_usage", [], |r| r.get(0))
        .unwrap();
    assert_eq!(usage, 2);
    assert_eq!(delete_conversations(db, None).unwrap(), Some(0));
    checkpoint(db);
}

#[test]
fn card_updates_keep_key_positions() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    seed(db);
    let stringify = |v: &Value| v.to_string();
    let CardUpdate::Updated(card) = update_card(
        db,
        "t-1",
        "k",
        |card| {
            card.insert("b".into(), json!(2));
            card.shift_remove("result");
            card.insert("state".into(), json!("done"));
        },
        stringify,
    )
    .unwrap() else {
        panic!("not updated")
    };
    assert_eq!(
        card.to_string(),
        r#"{"1":0,"2":0,"id":"k","b":2,"state":"done"}"#
    );
    let stored: String = db
        .query_row(
            "SELECT cards FROM assistant_turns WHERE id='t-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, format!("[{card}]"));
    assert!(matches!(
        update_card(db, "nope", "k", |_| {}, stringify).unwrap(),
        CardUpdate::UnknownTurn
    ));
    assert!(matches!(
        update_card(db, "t-1", "nope", |_| {}, stringify).unwrap(),
        CardUpdate::UnknownCard
    ));
}

#[test]
fn an_older_store_gains_the_backend_columns() {
    let (_dir, mut store) = open();
    {
        let db = store.connection().unwrap();
        db.execute_batch(
            "CREATE TABLE assistant_settings(id INTEGER PRIMARY KEY CHECK(id=1), runner TEXT, account TEXT, limits TEXT NOT NULL, retention TEXT NOT NULL, rev INTEGER NOT NULL);
             CREATE TABLE assistant_conversations(id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at REAL NOT NULL, updated_at REAL NOT NULL);
             CREATE TABLE assistant_models(account TEXT PRIMARY KEY, models TEXT NOT NULL, at REAL NOT NULL);",
        )
        .unwrap();
    }
    let db = database(&mut store).unwrap();
    let columns = |table: &str| {
        db.prepare(&format!("PRAGMA table_info({table})"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert!(columns("assistant_settings").contains(&"backend".to_owned()));
    assert!(columns("assistant_conversations").contains(&"backend_session".to_owned()));
    assert!(columns("assistant_conversations").contains(&"context".to_owned()));
    assert!(columns("assistant_conversations").contains(&"summary".to_owned()));
    assert!(columns("assistant_conversations").contains(&"summary_upto".to_owned()));
    assert!(columns("assistant_settings").contains(&"model".to_owned()));
    assert!(columns("assistant_conversations").contains(&"account".to_owned()));
    assert!(columns("assistant_conversations").contains(&"backend".to_owned()));
    assert!(columns("assistant_models").contains(&"models".to_owned()));
    assert!(columns("assistant_models").contains(&"adapter".to_owned()));
}

#[test]
fn a_conversation_reads_back_its_last_valid_context_figure() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    seed(db);
    let figure = |text: &str| {
        db.execute(
            "UPDATE assistant_conversations SET context=? WHERE id='c-new'",
            [text],
        )
        .unwrap();
        conversation_context(db, "c-new").unwrap().to_string()
    };
    assert_eq!(conversation_context(db, "c-new").unwrap(), Value::Null);
    assert_eq!(
        figure(r#"{"used":568,"max":1000000,"estimated":false}"#),
        r#"{"used":568,"max":1000000,"estimated":false}"#
    );
    assert_eq!(
        figure(r#"{"used":1.4,"max":10,"estimated":true}"#),
        r#"{"used":1,"max":10,"estimated":true}"#
    );
    // A figure past the window reads as full; anything that does not validate reads as none.
    assert_eq!(
        figure(r#"{"used":50,"max":10}"#),
        r#"{"used":10,"max":10,"estimated":false}"#
    );
    for bad in [
        "not json",
        r#"{"used":-1,"max":10}"#,
        r#"{"used":1,"max":0}"#,
        r#"{"used":1,"max":1e12}"#,
        r#"{"used":0,"max":0.3}"#,
        r#"{"used":"1","max":10}"#,
        "null",
    ] {
        assert_eq!(figure(bad), "null", "{bad}");
    }
    assert_eq!(conversation_context(db, "c-unknown").unwrap(), Value::Null);
}

#[test]
fn items_are_stored_rows_or_synthesised_and_leave_with_their_turn() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    seed(db);
    db.execute_batch(
        "UPDATE assistant_turns SET tool_calls='[{\"name\":\"snapshot\"},{\"x\":1},{\"name\":\"odd \\n  name\"}]' WHERE id='t-1';
         INSERT INTO assistant_items VALUES('t-2:a',  't-2', 2, '{\"id\":\"t-2:a\",\"seq\":2,\"rev\":3}'),('t-2:q','t-2',1,'{\"id\":\"t-2:q\",\"seq\":1,\"rev\":1}');",
    )
    .unwrap();
    let synthesised = turn(db, "t-1").unwrap().unwrap()["items"].to_string();
    assert_eq!(
        synthesised,
        r#"[{"id":"t-1:q","turnId":"t-1","seq":1,"rev":1,"kind":"question","text":"q"},{"id":"t-1:t1","turnId":"t-1","seq":2,"rev":1,"kind":"tool","name":"snapshot","category":"read","verb":"Read","target":"status","state":"done","ms":null,"output":null,"truncated":false},{"id":"t-1:t2","turnId":"t-1","seq":3,"rev":1,"kind":"tool","name":"odd \n  name","category":"other","verb":"Ran","target":"odd name","state":"done","ms":null,"output":null,"truncated":false},{"id":"t-1:a","turnId":"t-1","seq":4,"rev":1,"kind":"answer","text":"a","state":"done"}]"#
    );
    let stored = turn(db, "t-2").unwrap().unwrap()["items"].to_string();
    assert_eq!(
        stored,
        r#"[{"id":"t-2:q","seq":1,"rev":1},{"id":"t-2:a","seq":2,"rev":3}]"#
    );
    delete_conversations(db, Some("c-new")).unwrap();
    let left: i64 = db
        .query_row("SELECT COUNT(*) FROM assistant_items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn a_running_turn_with_no_items_has_only_its_question() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    seed(db);
    let items = turn(db, "t-2").unwrap().unwrap()["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
}

#[test]
fn retention_removes_item_rows() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    seed(db);
    db.execute_batch("INSERT INTO assistant_items VALUES('t-1:q','t-1',0,'{}')")
        .unwrap();
    enforce_retention(db, 1_000_000.0, 1, 200).unwrap();
    let left: i64 = db
        .query_row("SELECT COUNT(*) FROM assistant_items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn a_turn_whose_owner_is_gone_is_settled_at_once_and_any_turn_past_the_limit_is_settled() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    db.execute_batch(
        "INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('c','C',1.0,1.0);
         INSERT INTO assistant_turns(id,conversation_id,seq,at,question,state,scope,pid,pid_start) VALUES
           ('dead',     'c',1,1900.0,'q','running','{}',111,'s-111'),
           ('recycled', 'c',2,1900.0,'q','running','{}',222,'s-old'),
           ('alive',    'c',3,1900.0,'q','running','{}',222,'s-222'),
           ('pid-only', 'c',4,1900.0,'q','running','{}',222,NULL),
           ('ownerless','c',5,1900.0,'q','running','{}',NULL,NULL),
           ('stuck',    'c',6,1000.0,'q','running','{}',222,'s-222'),
           ('done',     'c',7,1000.0,'q','done','{}',111,'s-111');",
    )
    .unwrap();
    // Only a full identity is ever asked about: pid 222 is alive and started at `s-222`.
    let alive = |pid: i64, start: &str| pid == 222 && start == "s-222";
    let mut settled = settle_interrupted(db, 2000.0, INTERRUPTED_AFTER_S, alive).unwrap();
    settled.sort();
    // Gone owners at once (a recycled pid is gone too); a turn past the limit whatever its owner.
    assert_eq!(settled, ["dead", "recycled", "stuck"]);
    let state = |id: &str| -> (String, Option<String>) {
        db.query_row(
            "SELECT state,error FROM assistant_turns WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    assert_eq!(
        state("dead"),
        ("error".to_owned(), Some(INTERRUPTED.to_owned()))
    );
    // A pid without its start identity proves nothing: such a turn waits out the limit like an ownerless one.
    for id in ["alive", "pid-only", "ownerless"] {
        assert_eq!(state(id).0, "running", "{id}");
    }
    assert_eq!(state("done"), ("done".to_owned(), None));
    assert_eq!(
        live_turn(db, 2000.0, 300.0, alive).unwrap().as_deref(),
        Some("alive")
    );
    db.execute_batch("UPDATE assistant_turns SET state='done' WHERE id='alive'")
        .unwrap();
    assert_eq!(
        live_turn(db, 2000.0, 300.0, |_, _| false)
            .unwrap()
            .as_deref(),
        Some("pid-only")
    );
    // Past the limit nothing holds the slot.
    assert_eq!(
        live_turn(db, 2300.0, 300.0, |_, _| true)
            .unwrap()
            .as_deref(),
        None
    );
}

#[test]
fn an_older_store_gains_the_turn_owner_column() {
    let (_dir, mut store) = open();
    {
        let db = store.connection().unwrap();
        db.execute_batch(
            "CREATE TABLE assistant_turns(id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, seq INTEGER NOT NULL, at REAL NOT NULL, question TEXT NOT NULL, answer TEXT, state TEXT NOT NULL, error TEXT, account TEXT, scope TEXT NOT NULL, tool_calls TEXT NOT NULL DEFAULT '[]', cards TEXT NOT NULL DEFAULT '[]', citations TEXT NOT NULL DEFAULT '[]');",
        )
        .unwrap();
    }
    let db = database(&mut store).unwrap();
    let names: Vec<String> = db
        .prepare("PRAGMA table_info(assistant_turns)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(names.contains(&"pid".to_owned()));
}

#[test]
fn a_fork_has_new_ids_no_session_no_usage_and_no_waiting_card() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    db.execute_batch(
        "INSERT INTO assistant_conversations(id,title,created_at,updated_at,account,backend,backend_session,context,summary,summary_upto)
           VALUES('c','Chat',1.0,2.0,'ep','pacer','{\"handle\":\"h\",\"account\":\"ep\",\"backend\":\"pacer\"}','{\"used\":1,\"max\":2,\"estimated\":false}','sum',2);
         INSERT INTO assistant_turns(id,conversation_id,seq,at,question,answer,state,scope,cards) VALUES
           ('t1','c',1,1.0,'one','a1','done','{}','[{\"id\":\"k1\",\"op\":\"task.stop\",\"state\":\"pending\"},{\"id\":\"k2\",\"op\":\"task.retry\",\"state\":\"done\"},{\"id\":\"k3\",\"op\":\"navigate\",\"state\":\"pending\"}]'),
           ('t2','c',2,2.0,'two','a2','done','{}','[]'),
           ('t3','c',3,3.0,'three',NULL,'running','{}','[]');
         INSERT INTO assistant_items VALUES('t1:q','t1',1,'{\"id\":\"t1:q\",\"turnId\":\"t1\",\"seq\":1,\"kind\":\"question\"}'),
           ('t1:p1','t1',2,'{\"id\":\"t1:p1\",\"turnId\":\"t1\",\"seq\":2,\"kind\":\"proposal\",\"cardId\":\"k1\"}'),
           ('t1:p2','t1',3,'{\"id\":\"t1:p2\",\"turnId\":\"t1\",\"seq\":3,\"kind\":\"proposal\",\"cardId\":\"k2\"}');
         INSERT INTO assistant_usage(turn_id,conversation_id,at,account) VALUES('t1','c',1.0,'ep');",
    )
    .unwrap();
    let Fork::Forked(copy) =
        fork_conversation(db, "c", Some("t2"), 50.0, |v| v.to_string()).unwrap()
    else {
        panic!("forked")
    };
    assert_ne!(copy, "c");
    let (title, session, context, summary): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = db
        .query_row(
            "SELECT title,backend_session,context,summary FROM assistant_conversations WHERE id=?",
            [&copy],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(title, "Chat (copy)");
    assert_eq!((session, context), (None, None));
    assert_eq!(summary.as_deref(), Some("sum"));
    let turns: Vec<(String, i64)> = db
        .prepare("SELECT id,seq FROM assistant_turns WHERE conversation_id=? ORDER BY seq")
        .unwrap()
        .query_map([&copy], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(turns.iter().map(|t| t.1).collect::<Vec<_>>(), [1, 2]);
    assert!(
        turns
            .iter()
            .all(|(id, _)| !["t1", "t2", "t3"].contains(&id.as_str()))
    );
    let cards: String = db
        .query_row(
            "SELECT cards FROM assistant_turns WHERE id=?",
            [&turns[0].0],
            |r| r.get(0),
        )
        .unwrap();
    // The decided card and the link stay; the proposal still waiting for an answer stays with the original.
    assert!(cards.contains("k2") && cards.contains("k3") && !cards.contains("k1"));
    let items: Vec<String> = db
        .prepare("SELECT id FROM assistant_items WHERE turn_id=? ORDER BY seq")
        .unwrap()
        .query_map([&turns[0].0], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        items,
        [format!("{}:q", turns[0].0), format!("{}:p2", turns[0].0)]
    );
    let usage: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM assistant_usage WHERE conversation_id=?",
            [&copy],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(usage, 0);
    // A summary that stands in for turns the fork stops short of does not come along.
    let Fork::Forked(short) =
        fork_conversation(db, "c", Some("t1"), 50.0, |v| v.to_string()).unwrap()
    else {
        panic!("forked")
    };
    let summary: Option<String> = db
        .query_row(
            "SELECT summary FROM assistant_conversations WHERE id=?",
            [&short],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(summary, None);
}

#[test]
fn a_settled_turn_loses_its_grants_and_a_live_one_keeps_them() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    db.execute_batch(
        "INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('c','C',1.0,1.0);
         INSERT INTO assistant_turns(id,conversation_id,seq,at,question,state,scope,pid,pid_start) VALUES
           ('gone','c',1,1900.0,'q','running','{}',111,'s-111'),
           ('live','c',2,1900.0,'q','running','{}',222,'s-222');",
    )
    .unwrap();
    let gone = grants::issue(db, "gone", "c", 9000.0, 1900.0).unwrap();
    let live = grants::issue(db, "live", "c", 9000.0, 1900.0).unwrap();
    let alive = |pid: i64, start: &str| pid == 222 && start == "s-222";
    assert_eq!(
        settle_interrupted(db, 2000.0, INTERRUPTED_AFTER_S, alive).unwrap(),
        ["gone"]
    );
    assert!(grants::authorize(db, &gone, 2000.0).unwrap().is_none());
    assert!(grants::authorize(db, &live, 2000.0).unwrap().is_some());
}
