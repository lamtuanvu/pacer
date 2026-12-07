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
