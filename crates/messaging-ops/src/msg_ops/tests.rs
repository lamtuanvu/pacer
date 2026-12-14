#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::HashMap;

fn ctx(env: &[(&str, &str)]) -> Ctx {
    Ctx::with(
        "/home/u".into(),
        "/home/u/.pacer".into(),
        env.iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect::<HashMap<_, _>>(),
        1.0,
    )
}

fn id(env: &[(&str, &str)], cwd: &str) -> Caller {
    caller(&ctx(env), Some(cwd)).unwrap()
}

#[test]
fn caller_follows_typescript_precedence() {
    let local = Caller::Id("external:local".into());
    let human = Caller::Id("human".into());
    assert_eq!(id(&[], "/tmp"), local);
    assert_eq!(
        id(&[("PACER_WORK_GRANT", "pwg_x")], "/tmp"),
        Caller::Forward
    );
    assert_eq!(
        id(&[("PACER_ENFORCEMENT_TOKEN", "pet_x")], "/tmp"),
        Caller::Forward
    );
    assert_eq!(
        id(
            &[("PACER_ROLE", "executor"), ("PACER_TASK_ID", "t-1")],
            "/tmp"
        ),
        Caller::Id("task:t-1".into())
    );
    let error = caller(&ctx(&[("PACER_ROLE", "executor")]), Some("/tmp")).unwrap_err();
    assert_eq!(error.code, Code::NotAllowed);
    assert_eq!(error.message, "Executor identity is unknown");
    assert_eq!(error.data.unwrap()["layer"], "identity");
    assert_eq!(id(&[(CALLER_AUTH_ENV, "app")], "/tmp"), human);
    assert_eq!(
        id(&[(CALLER_AUTH_ENV, "app"), ("CLAUDECODE", "1")], "/tmp"),
        human
    );
    assert_eq!(
        id(&[(CALLER_AUTH_ENV, "session"), ("CLAUDECODE", "1")], "/tmp"),
        Caller::Id("external:claude-code".into())
    );
    assert_eq!(id(&[(CALLER_AUTH_ENV, "session")], "/tmp"), human);
    assert_eq!(
        id(
            &[
                (CALLER_AUTH_ENV, "app"),
                ("PACER_ROLE", "executor"),
                ("PACER_TASK_ID", "t")
            ],
            "/tmp"
        ),
        Caller::Id("task:t".into())
    );
}

#[test]
fn executor_and_orca_worktrees_follow_cwd_rules() {
    let task = "t-20260101-000000-abcd";
    assert_eq!(
        id(
            &[("PACER_TASK_ID", task)],
            &format!("/home/u/.pacer/worktrees/repo/{task}/src")
        ),
        Caller::Id(format!("task:{task}"))
    );
    assert_eq!(
        id(&[], &format!("/home/u/.pacer/worktrees/{task}")),
        Caller::Id("external:local".into())
    );
    assert_eq!(
        id(&[], &format!("/x/orca/workspaces/ws/pacer-{task}-codex/a")),
        Caller::Forward
    );
    assert_eq!(
        id(&[], &format!("/x/orca/workspaces/ws/pacer-{task}-")),
        Caller::Id("external:local".into())
    );
    assert_eq!(
        id(&[], "/x/orca/workspaces/pacer/pinfish"),
        Caller::Id("external:local".into())
    );
}

#[test]
fn planner_identity_matches_typescript_cleaning() {
    let planner = |env: &[(&str, &str)]| planner_participant(&ctx(env));
    assert_eq!(
        planner(&[("PACER_PLANNER_SESSION", "codex:a b/😀")]),
        Some("external:codex:a-b---".into())
    );
    assert_eq!(
        planner(&[("PACER_PLANNER_SESSION", "claude-code:")]),
        Some("external:claude-code".into())
    );
    assert_eq!(
        planner(&[("PACER_PLANNER_SESSION", "codex:a\nb")]),
        Some("external:codex:a-b".into())
    );
    assert_eq!(
        planner(&[("PACER_PLANNER_SESSION", "x y")]),
        Some("external:x-y".into())
    );
    let long = "a".repeat(200);
    assert_eq!(
        planner(&[("PACER_PLANNER_SESSION", &format!("codex:{long}"))]),
        Some(format!("external:codex:{}", &long[..96]))
    );
    assert_eq!(
        planner(&[("CLAUDECODE", "1")]),
        Some("external:claude-code".into())
    );
    assert_eq!(
        planner(&[("CODEX_SANDBOX", "seatbelt")]),
        Some("external:codex".into())
    );
    assert_eq!(
        planner(&[("CODEX_THREAD_ID", "abc")]),
        Some("external:codex:abc".into())
    );
    assert_eq!(planner(&[("CODEX_HOME", "/x")]), None);
}

#[test]
fn params_match_zod_issue_order() {
    let issues = |op: fn(&Value) -> Result<(), CoreError>, v: Value| op(&v).unwrap_err().message;
    fn inbox(v: &Value) -> Result<(), CoreError> {
        let mut p = Params::new(v)?;
        p.optional_bool("unread_only");
        p.optional_limit("limit");
        p.finish(&["unread_only", "limit"])
    }
    fn read(v: &Value) -> Result<(), CoreError> {
        let mut p = Params::new(v)?;
        p.ids("ids");
        p.finish(&["ids"])
    }
    assert!(inbox(&Value::Null).is_ok());
    assert_eq!(
        issues(inbox, json!({"limit": -0.5, "unread_only": 1})),
        "unread_only: Invalid input: expected boolean, received number; limit: Invalid input: expected int, received number"
    );
    assert_eq!(
        issues(inbox, json!({"limit": 1e300})),
        "limit: Too big: expected int to be <=9007199254740991; limit: Too big: expected number to be <=1000"
    );
    assert_eq!(
        issues(inbox, json!({"bogus": 1, "other": 2, "limit": 0})),
        "limit: Too small: expected number to be >=1; params: Unrecognized keys: \"bogus\", \"other\""
    );
    assert_eq!(
        issues(inbox, json!([])),
        "params: Invalid input: expected object, received array"
    );
    assert_eq!(
        issues(read, json!({"ids": [1, "x".repeat(65)]})),
        "ids.0: Invalid input: expected string, received number; ids.1: Too big: expected string to have <=64 characters"
    );
    assert_eq!(
        issues(read, json!({"ids": [], "z": 1})),
        "ids: Too small: expected array to have >=1 items; params: Unrecognized key: \"z\""
    );
    assert!(read(&json!({"ids": ["😀".repeat(64)]})).is_ok());
}

#[test]
fn human_receipts_and_grants_stay_forwarded() {
    assert!(msg_stays_forwarded(
        "msg.read",
        &ctx(&[(CALLER_AUTH_ENV, "app")])
    ));
    assert!(!msg_stays_forwarded(
        "msg.inbox",
        &ctx(&[(CALLER_AUTH_ENV, "app")])
    ));
    assert!(msg_stays_forwarded(
        "msg.log",
        &ctx(&[("PACER_WORK_GRANT", "pwg_x")])
    ));
    assert!(!msg_stays_forwarded(
        "msg.send",
        &ctx(&[(CALLER_AUTH_ENV, "app")])
    ));
}

#[tokio::test]
async fn tree_status_lists_the_root_first_and_reads_turn_state() {
    let dir = tempfile::tempdir().unwrap();
    let home = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 1.0);
    let root = "t-20260101-000000-0001";
    let child = "t-20260101-000000-0002";
    let mut store = TaskStore::open(dir.path()).unwrap();
    let task = |id: &str, state: &str, extra: Value| {
        let mut t = json!({"id":id,"rev":1,"state":state,"createdAt":1,"updatedAt":1,"brief":{"goal":"g","repo":"/r"},"attempts":[],"source":"cli"});
        t.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        t
    };
    store
        .insert(
            &task(
                root,
                "running",
                json!({"executor":"codex","pendingTurn":{"at":4.0}}),
            ),
            1.0,
        )
        .unwrap();
    store
        .insert(
            &task(child, "done", json!({"dismissed":0,"msgClosed":1})),
            1.0,
        )
        .unwrap();
    store.connection().unwrap().execute_batch(&format!(
        "CREATE TABLE work_nodes(task_id TEXT PRIMARY KEY, parent_id TEXT, root_id TEXT NOT NULL, depth INTEGER NOT NULL, options TEXT NOT NULL);
         INSERT INTO work_nodes VALUES('{child}','{root}','{root}',1,'{{}}'),('{root}',NULL,'{root}',0,'{{}}');
         CREATE TABLE msg_turns(id TEXT PRIMARY KEY, task_id TEXT NOT NULL, root_id TEXT NOT NULL, started_at REAL NOT NULL, ended_at REAL NULL, outcome TEXT NULL);
         INSERT INTO msg_turns VALUES('u','{child}','task:{root}',1,NULL,NULL);"
    )).unwrap();
    let out = tree_status(&home, json!({"task": child})).await.unwrap();
    assert_eq!(out["root"], format!("task:{root}"));
    assert_eq!(out["turns"], 1);
    assert_eq!(
        out["nodes"][0],
        json!({"id":format!("task:{root}"),"state":"running","closed":false,"pendingTurn":{"at":4},"pending":0,"executor":"codex"})
    );
    assert_eq!(out["nodes"][1]["closed"], true);
    let missing = tree_status(&home, json!({"task": "t-20990101-000000-ffff"}))
        .await
        .unwrap();
    assert_eq!(
        missing["nodes"],
        json!([{"id":"task:t-20990101-000000-ffff","state":"missing","closed":true,"pendingTurn":null,"pending":0,"executor":null}])
    );
    let executor = Ctx::with(
        dir.path().into(),
        dir.path().into(),
        [
            ("PACER_ROLE".to_owned(), "executor".to_owned()),
            (
                "PACER_TASK_ID".to_owned(),
                "t-20990101-000000-ffff".to_owned(),
            ),
        ]
        .into(),
        1.0,
    );
    assert_eq!(
        tree_status(&executor, json!({"task": child}))
            .await
            .unwrap_err()
            .code,
        Code::NotAllowed
    );
    assert!(msg_stays_forwarded(
        "tree.status",
        &ctx(&[("PACER_ENFORCEMENT_TOKEN", "x")])
    ));
}

#[test]
fn answers_with_reply_targets_forward_before_native_effects() {
    assert!(msg_answer_stays_forwarded(
        "msg.send",
        &ctx(&[]),
        &json!({"kind": "answer", "reply_to": "q"})
    ));
    assert!(msg_answer_stays_forwarded(
        "msg.send",
        &ctx(&[]),
        &json!({"kind": "answer", "reply_to": ""})
    ));
    assert!(!msg_answer_stays_forwarded(
        "msg.send",
        &ctx(&[]),
        &json!({"kind": "answer"})
    ));
    assert!(!msg_answer_stays_forwarded(
        "msg.send",
        &ctx(&[]),
        &json!({"kind": "message", "reply_to": "q"})
    ));
    assert!(!msg_answer_stays_forwarded(
        "msg.read",
        &ctx(&[]),
        &json!({"kind": "answer", "reply_to": "q"})
    ));
}

#[test]
fn a_work_grant_names_its_running_task_only_while_it_is_live() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let home = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 10.0);
    let task = "t-20261211-000000-abcd";
    let mut store = TaskStore::open(dir.path()).unwrap();
    store
        .insert(
            &json!({"id": task, "rev": 1, "state": "running", "createdAt": 1.0,
                "brief": {"goal": "g", "repo": "/r"}, "attempts": []}),
            1.0,
        )
        .unwrap();
    let token = format!("pwg_{}", "ab".repeat(32));
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    let db = store.connection().unwrap();
    db.execute_batch(
        "CREATE TABLE work_grants(hash TEXT PRIMARY KEY, task_id TEXT NOT NULL, \
         attempt INTEGER NOT NULL, expires REAL NOT NULL, revoked INTEGER NOT NULL DEFAULT 0, \
         kind TEXT NOT NULL DEFAULT 'work', conversation_id TEXT NOT NULL DEFAULT '')",
    )
    .unwrap();
    db.execute(
        "INSERT INTO work_grants(hash,task_id,attempt,expires) VALUES(?,?,1,20.0)",
        [&hash, task],
    )
    .unwrap();
    drop(store);
    assert_eq!(grant_task(&home, &token).as_deref(), Some(task));
    // A malformed, unknown or expired grant names nobody.
    assert_eq!(grant_task(&home, "pwg_x"), None);
    assert_eq!(grant_task(&home, &format!("pwg_{}", "cd".repeat(32))), None);
    let later = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 30.0);
    assert_eq!(grant_task(&later, &token), None);
}

#[test]
fn a_grant_row_without_a_kind_is_a_work_grant_and_an_empty_kind_is_not() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let home = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 10.0);
    let task = "t-20261211-000000-abcd";
    let mut store = TaskStore::open(dir.path()).unwrap();
    store
        .insert(
            &json!({"id": task, "rev": 1, "state": "running", "createdAt": 1.0,
                "brief": {"goal": "g", "repo": "/r"}, "attempts": []}),
            1.0,
        )
        .unwrap();
    let (old, null, other, empty) = (
        format!("pwg_{}", "ab".repeat(32)),
        format!("pwg_{}", "cd".repeat(32)),
        format!("pwg_{}", "ef".repeat(32)),
        format!("pwg_{}", "01".repeat(32)),
    );
    let hash = |t: &str| format!("{:x}", Sha256::digest(t.as_bytes()));
    let db = store.connection().unwrap();
    // A table from before the kind column, then one with it, where a NULL kind is still work.
    db.execute_batch(
        "CREATE TABLE work_grants(hash TEXT PRIMARY KEY, task_id TEXT NOT NULL, \
         attempt INTEGER NOT NULL, expires REAL NOT NULL, revoked INTEGER NOT NULL DEFAULT 0)",
    )
    .unwrap();
    db.execute(
        "INSERT INTO work_grants(hash,task_id,attempt,expires) VALUES(?,?,1,20.0)",
        [&hash(&old), task],
    )
    .unwrap();
    assert_eq!(grant_task(&home, &old).as_deref(), Some(task));
    db.execute_batch("ALTER TABLE work_grants ADD COLUMN kind TEXT")
        .unwrap();
    for (token, kind) in [
        (&null, None),
        (&other, Some("conversation")),
        (&empty, Some("")),
    ] {
        db.execute(
            "INSERT INTO work_grants(hash,task_id,attempt,expires,kind) VALUES(?,?,1,20.0,?)",
            rusqlite::params![hash(token), task, kind],
        )
        .unwrap();
    }
    drop(store);
    assert_eq!(grant_task(&home, &null).as_deref(), Some(task));
    assert_eq!(grant_task(&home, &other), None);
    assert_eq!(grant_task(&home, &empty), None);
}

#[test]
fn only_the_person_is_human_and_an_orchestrator_turn_never_is() {
    let human = |pairs: &[(&str, &str)]| is_human_caller(&ctx(pairs));
    assert!(human(&[(CALLER_AUTH_ENV, "app")]));
    assert!(human(&[(CALLER_AUTH_ENV, "session")]));
    assert!(!human(&[]));
    assert!(!human(&[
        (CALLER_AUTH_ENV, "app"),
        ("PACER_RUN_GRANT", "prg_x")
    ]));
    assert!(!human(&[
        (CALLER_AUTH_ENV, "app"),
        ("PACER_ROLE", "orchestrator")
    ]));
    assert!(!human(&[
        (CALLER_AUTH_ENV, "session"),
        ("PACER_ROLE", "executor")
    ]));
}
