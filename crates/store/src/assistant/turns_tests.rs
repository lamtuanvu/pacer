#![allow(clippy::unwrap_used)]
use super::*;
use crate::TaskStore;
use crate::assistant::{database, turn};

fn open() -> (tempfile::TempDir, TaskStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskStore::open(dir.path()).unwrap();
    (dir, store)
}

fn new_turn<'a>(conversation: Option<&'a str>, owner: Option<&'a Owner>, now: f64) -> NewTurn<'a> {
    static SCOPE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    NewTurn {
        conversation_id: conversation,
        seed_from: None,
        question: "How   is\tthe budget?",
        scope: SCOPE.get_or_init(|| json!({"kind": "dispatch", "days": 7})),
        account: Some("ep"),
        backend: "pacer",
        now,
        owner,
        older_than: 300.0,
    }
}

fn started(start: Start) -> (String, String) {
    match start {
        Start::Started {
            conversation_id,
            turn_id,
        } => (conversation_id, turn_id),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_turn_starts_a_conversation_records_its_owner_and_counts_against_the_day() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    let owner = Owner {
        pid: 42,
        start: "boot:123".into(),
    };
    let (conversation, turn_id) =
        started(start_turn(db, &new_turn(None, Some(&owner), 1000.0), &|_, _| true).unwrap());
    assert!(conversation.starts_with("conv-") && turn_id.starts_with("turn-"));
    let (title, account, backend): (String, String, String) = db
        .query_row(
            "SELECT title,account,backend FROM assistant_conversations WHERE id=?",
            [&conversation],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (title.as_str(), account.as_str(), backend.as_str()),
        ("How is the budget?", "ep", "pacer")
    );
    let (pid, start, state): (i64, String, String) = db
        .query_row(
            "SELECT pid,pid_start,state FROM assistant_turns WHERE id=?",
            [&turn_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (pid, start.as_str(), state.as_str()),
        (42, "boot:123", "running")
    );
    assert_eq!(turns_since(db, 999.0).unwrap(), 1);
    // A second ask while the owner lives is refused; once the owner is gone the slot is free.
    let second = start_turn(db, &new_turn(Some(&conversation), None, 1001.0), &|_, _| {
        true
    })
    .unwrap();
    assert_eq!(second, Start::Busy(turn_id.clone()));
    let third = start_turn(db, &new_turn(Some(&conversation), None, 1001.0), &|_, _| {
        false
    })
    .unwrap();
    let (same, next) = started(third);
    assert_eq!(same, conversation);
    let seq: i64 = db
        .query_row("SELECT seq FROM assistant_turns WHERE id=?", [&next], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(seq, 2);
    db.execute(
        "UPDATE assistant_turns SET state='done' WHERE id=?",
        [&next],
    )
    .unwrap();
    assert_eq!(
        start_turn(db, &new_turn(Some("conv-nope"), None, 1002.0), &|_, _| {
            false
        })
        .unwrap(),
        Start::UnknownConversation
    );
}

#[test]
fn finishing_stores_the_journal_usage_and_state_in_one_write() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    let (conversation, turn_id) =
        started(start_turn(db, &new_turn(None, None, 1000.0), &|_, _| true).unwrap());
    let items = [
        json!({"id": format!("{turn_id}:q"), "turnId": turn_id, "kind": "question", "text": "q", "seq": 1, "rev": 1}),
        json!({"id": format!("{turn_id}:a"), "turnId": turn_id, "kind": "answer", "text": "fine", "state": "done", "seq": 2, "rev": 1}),
    ];
    let usage = UsageRow {
        input: 12,
        output: 5,
        cache_read: None,
        cache_write: None,
        coverage: "measured".into(),
    };
    finish_turn(
        db,
        &turn_id,
        &Finished {
            state: "done",
            answer: Some("fine"),
            error: None,
            cards: &[],
            citations: &[json!({"label": "x", "href": "#/tasks/x"})],
            tool_calls: &[json!({"name": "budget", "ok": true})],
            usage: Some(&usage),
            items: &items,
            now: 1010.0,
        },
        |v| v.to_string(),
    )
    .unwrap();
    let view = turn(db, &turn_id).unwrap().unwrap();
    assert_eq!(view["state"], "done");
    assert_eq!(view["answer"], "fine");
    assert_eq!(
        view["usage"],
        json!({"input": 12, "output": 5, "coverage": "measured"})
    );
    assert_eq!(view["items"], json!(items));
    assert_eq!(view["citations"][0]["label"], "x");
    let updated: f64 = db
        .query_row(
            "SELECT updated_at FROM assistant_conversations WHERE id=?",
            [&conversation],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(updated, 1010.0);
    assert_eq!(
        conversation_window(db, &conversation, "other").unwrap(),
        [("How   is\tthe budget?".to_owned(), "fine".to_owned())]
    );
}

#[test]
fn a_summary_is_written_only_over_the_state_it_was_built_from() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    db.execute_batch(
        "INSERT INTO assistant_conversations(id,title,created_at,updated_at,backend_session,context) VALUES('c','C',1.0,1.0,'{\"handle\":\"h\",\"account\":\"ep\",\"backend\":\"pacer\"}','{\"used\":5,\"max\":10,\"estimated\":true}');
         INSERT INTO assistant_turns(id,conversation_id,seq,at,question,answer,state,scope) VALUES
           ('t1','c',1,1.0,'q1','a1','done','{}'),('t2','c',2,2.0,'q2',NULL,'error','{}'),('t3','c',3,3.0,'q3','a3','done','{}');",
    )
    .unwrap();
    let span = unsummarised(db, "c", None).unwrap().unwrap();
    assert_eq!(span.turns.len(), 2);
    assert_eq!((span.tip, span.busy, span.upto), (3, false, 0));
    assert_eq!(
        backend_session(db, "c").unwrap(),
        Some(BackendSession {
            handle: "h".into(),
            account: "ep".into(),
            backend: "pacer".into()
        })
    );
    assert!(write_summary(db, "c", &span, "short", 3).unwrap());
    assert_eq!(
        read_summary(db, "c").unwrap(),
        Some(Summary {
            text: "short".into(),
            upto: 3
        })
    );
    // The session and the figure describe the longer history, so they go with it.
    assert_eq!(backend_session(db, "c").unwrap(), None);
    // Based on a state that has moved on: nothing changes.
    assert!(!write_summary(db, "c", &span, "again", 3).unwrap());
    assert!(unsummarised(db, "nope", None).unwrap().is_none());
    assert_eq!(conversation_home(db, "c").unwrap(), Some((None, None)));
}

#[test]
fn an_estimated_context_never_replaces_a_reported_one() {
    let (_dir, mut store) = open();
    let db = database(&mut store).unwrap();
    db.execute_batch("INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('c','C',1.0,1.0)")
        .unwrap();
    write_conversation_context(db, "c", 10, 100, false).unwrap();
    write_conversation_context(db, "c", 50, 100, true).unwrap();
    assert_eq!(
        crate::assistant::conversation_context(db, "c").unwrap(),
        json!({"used": 10, "max": 100, "estimated": false})
    );
}

#[test]
fn the_title_collapses_whitespace_and_keeps_eighty_units() {
    assert_eq!(title("a \n\t b"), "a b");
    let long = "é".repeat(100);
    assert_eq!(title(&long).chars().count(), 80);
    let emoji = "😀".repeat(50);
    assert_eq!(title(&emoji).chars().count(), 40);
}
