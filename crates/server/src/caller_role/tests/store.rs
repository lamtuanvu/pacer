//! The grant table against a real grant store (`tasks.db`): liveness, expiry, revocation,
//! attempts, enforcement tokens and run grants, through [`StoreCaller`] and the door.
#![allow(clippy::unwrap_used)]
use super::*;
use pacer_foundation::Ctx;
use pacer_hooks::NoopGrant;
use serde_json::json;
use std::collections::HashMap;

const NOW: f64 = 1_000_000.0;
const PARENT: &str = "t-20261210-120000-aaaa";
const CHILD: &str = "t-20261210-120001-bbbb";
const STEP: &str = "t-20261210-120002-cccc";

fn hex_token(prefix: &str, n: u8) -> String {
    format!("{prefix}{}", format!("{n:02x}").repeat(32))
}

fn hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

fn task(id: &str, state: &str, attempts: usize) -> Value {
    json!({
        "id": id, "rev": 1, "state": state, "createdAt": NOW - 100.0,
        "brief": {"repo": "/tmp/none", "goal": id},
        "attempts": vec![json!({"startedAt": NOW - 50.0}); attempts], "executor": "codex",
    })
}

struct World {
    _home: tempfile::TempDir,
    ctx: Ctx,
}

impl World {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            home.path().to_path_buf(),
            home.path().to_path_buf(),
            HashMap::new(),
            NOW,
        );
        let mut store = pacer_store::TaskStore::open(home.path()).unwrap();
        for (id, state) in [(PARENT, "running"), (CHILD, "running"), (STEP, "running")] {
            store.insert(&task(id, state, 0), NOW).unwrap();
        }
        store
            .connection()
            .unwrap()
            .execute_batch(
                "CREATE TABLE work_nodes(task_id TEXT PRIMARY KEY, parent_id TEXT, root_id TEXT NOT NULL, depth INTEGER NOT NULL, options TEXT NOT NULL);
                 CREATE TABLE work_grants(hash TEXT PRIMARY KEY, task_id TEXT NOT NULL, attempt INTEGER NOT NULL, expires REAL NOT NULL, revoked INTEGER NOT NULL DEFAULT 0, kind TEXT NOT NULL DEFAULT 'work', conversation_id TEXT NOT NULL DEFAULT '');
                 CREATE TABLE enforcement_tokens(hash TEXT PRIMARY KEY, task_id TEXT NOT NULL, attempt INTEGER NOT NULL, expires REAL NOT NULL, revoked INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE workflow_runs(id TEXT PRIMARY KEY, status TEXT);
                 CREATE TABLE workflow_turns(id TEXT PRIMARY KEY, run_id TEXT, task_id TEXT, status TEXT DEFAULT 'running', deadline REAL DEFAULT 9e15);",
            )
            .unwrap();
        let world = Self { _home: home, ctx };
        world.sql(&format!(
            "INSERT INTO work_nodes VALUES('{PARENT}',NULL,'{PARENT}',0,'{{}}'),('{CHILD}','{PARENT}','{PARENT}',1,'{{}}'),('{STEP}',NULL,'{STEP}',0,'{{\"delegationEnforcement\":\"strict\"}}')"
        ));
        world
    }

    fn sql(&self, sql: &str) {
        let db = rusqlite::Connection::open(self.ctx.pacer_home.join("state/tasks.db")).unwrap();
        db.execute_batch(sql).unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn grant(
        &self,
        token: &str,
        task: &str,
        attempt: i64,
        expires: f64,
        revoked: i64,
        kind: &str,
        scope: &str,
    ) {
        self.sql(&format!(
            "INSERT INTO work_grants VALUES('{}','{task}',{attempt},{expires},{revoked},'{kind}','{scope}')",
            hash(token)
        ));
    }

    fn ports(&self) -> StoreCaller<'_> {
        StoreCaller {
            ctx: &self.ctx,
            cwd: std::path::PathBuf::from("/nonexistent-cwd"),
        }
    }

    fn check(&self, pairs: &[(&str, &str)], op: &str, params: Value) -> Result<(), CoreError> {
        let env: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        let ports = self.ports();
        Caller {
            env: &env,
            ports: &ports,
            grants: &NoopGrant,
        }
        .check(op, &params)
    }
}

#[test]
fn a_work_grant_is_live_only_while_unexpired_unrevoked_and_on_the_current_attempt() {
    let w = World::new();
    let (live, expired, revoked, stale) = (
        hex_token("pwg_", 1),
        hex_token("pwg_", 2),
        hex_token("pwg_", 3),
        hex_token("pwg_", 4),
    );
    w.grant(&live, PARENT, 1, NOW + 60.0, 0, "work", "");
    w.grant(&expired, PARENT, 1, NOW - 1.0, 0, "work", "");
    w.grant(&revoked, PARENT, 1, NOW + 60.0, 1, "work", "");
    w.grant(&stale, PARENT, 2, NOW + 60.0, 0, "work", "");
    let ports = w.ports();
    assert_eq!(ports.bearer(&live).map(|b| b.task_id), Some(PARENT.into()));
    for dead in [&expired, &revoked, &stale] {
        assert_eq!(ports.bearer(dead), None, "{dead}");
        assert_eq!(
            w.check(
                &[("PACER_WORK_GRANT", dead)],
                "task.get",
                json!({"id": CHILD})
            )
            .unwrap_err()
            .message,
            "Expired or revoked work grant"
        );
    }
    // The stored kind must match the prefix.
    let wrong = hex_token("prg_", 5);
    w.grant(&wrong, PARENT, 1, NOW + 60.0, 0, "work", "");
    assert_eq!(ports.bearer(&wrong), None);
    // A task that no longer runs holds no grant.
    pacer_store::TaskStore::open(&w.ctx.pacer_home)
        .unwrap()
        .update_current(PARENT, NOW, |t| {
            t["state"] = json!("failed");
            Ok(())
        })
        .unwrap();
    assert_eq!(ports.bearer(&live), None);
}

#[test]
fn a_live_work_grant_reaches_its_subtree_and_reviews_only_below_itself() {
    let w = World::new();
    let live = hex_token("pwg_", 1);
    w.grant(&live, PARENT, 1, NOW + 60.0, 0, "work", "");
    let env = [
        ("PACER_WORK_GRANT", live.as_str()),
        ("PACER_ROLE", "executor"),
    ];
    w.check(&env, "task.get", json!({"id": CHILD})).unwrap();
    w.check(
        &env,
        "task.review",
        json!({"id": CHILD, "verdict": "accept"}),
    )
    .unwrap();
    assert_eq!(
        w.check(
            &env,
            "task.review",
            json!({"id": PARENT, "verdict": "accept"})
        )
        .unwrap_err()
        .message,
        TASK_REVIEW_REFUSAL
    );
    assert_eq!(
        w.check(&env, "task.get", json!({"id": STEP}))
            .unwrap_err()
            .message,
        "Operation is outside the delegated subtree"
    );
    // D12: a grant holder is still an executor, and never delegates onward.
    assert_eq!(
        w.check(&env, "task.delegate", json!({"goal": "g"}))
            .unwrap_err()
            .message,
        EXECUTOR_DELEGATE_ERROR
    );
    // Canvas is the explicit list, not a prefix.
    w.check(&env, "canvas.board.get", json!({})).unwrap();
    for op in [
        "canvas.project.close",
        "canvas.comment.add",
        "canvas.json.set",
    ] {
        assert_eq!(
            w.check(&env, op, json!({})).unwrap_err().message,
            "Operation is not allowed by this work grant",
            "{op}"
        );
    }
}

#[test]
fn an_enforcement_token_is_looked_up_in_its_own_table_and_needs_a_strict_running_attempt() {
    let w = World::new();
    let live = hex_token("pet_", 1);
    let loose = hex_token("pet_", 2);
    let expired = hex_token("pet_", 3);
    let revoked = hex_token("pet_", 4);
    let stale = hex_token("pet_", 5);
    for (token, task, attempt, expires, rev) in [
        (&live, STEP, 1, NOW + 60.0, 0),
        (&loose, PARENT, 1, NOW + 60.0, 0),
        (&expired, STEP, 1, NOW - 1.0, 0),
        (&revoked, STEP, 1, NOW + 60.0, 1),
        (&stale, STEP, 2, NOW + 60.0, 0),
    ] {
        w.sql(&format!(
            "INSERT INTO enforcement_tokens VALUES('{}','{task}',{attempt},{expires},{rev})",
            hash(token)
        ));
    }
    let ports = w.ports();
    assert_eq!(ports.bearer(&live).map(|b| b.task_id), Some(STEP.into()));
    for dead in [&loose, &expired, &revoked, &stale] {
        assert_eq!(ports.bearer(dead), None, "{dead}");
    }
    // A token stored as a work grant is not an enforcement identity.
    let planted = hex_token("pet_", 6);
    w.grant(&planted, STEP, 1, NOW + 60.0, 0, "enforcement", "");
    assert_eq!(ports.bearer(&planted), None);
    let env = [
        ("PACER_ENFORCEMENT_TOKEN", live.as_str()),
        ("PACER_ROLE", "executor"),
    ];
    w.check(&env, "dispatch.enforcement.denied", json!({}))
        .unwrap();
    assert_eq!(
        w.check(&env, "task.get", json!({"id": STEP}))
            .unwrap_err()
            .message,
        "Enforcement identity only reports a native child denial"
    );
    assert_eq!(
        w.check(
            &[("PACER_ENFORCEMENT_TOKEN", expired.as_str())],
            "dispatch.enforcement.denied",
            json!({})
        )
        .unwrap_err()
        .message,
        "Expired or revoked enforcement token"
    );
}

#[test]
fn a_run_grant_dies_with_its_run_and_must_match_the_task_identity() {
    let w = World::new();
    let live = hex_token("prg_", 1);
    let ended = hex_token("prg_", 2);
    w.sql("INSERT INTO workflow_runs VALUES('r-live','running'),('r-done','done')");
    w.sql(&format!(
        "INSERT INTO workflow_turns(id,run_id,task_id) VALUES('turn-1','r-live','{STEP}'),('turn-2','r-done','{STEP}')"
    ));
    w.grant(&live, "turn-1", 0, NOW + 60.0, 0, "run", "r-live");
    w.grant(&ended, "turn-2", 0, NOW + 60.0, 0, "run", "r-done");
    let env = [("PACER_RUN_GRANT", live.as_str())];
    w.check(&env, "run.get", json!({"id": "r-live"})).unwrap();
    assert_eq!(
        w.check(
            &[("PACER_RUN_GRANT", ended.as_str())],
            "run.get",
            json!({"id": "r-done"})
        )
        .unwrap_err()
        .message,
        "Expired or revoked run grant"
    );
    assert_eq!(
        w.check(
            &[
                ("PACER_RUN_GRANT", live.as_str()),
                ("PACER_TASK_ID", PARENT)
            ],
            "run.get",
            json!({"id": "r-live"})
        )
        .unwrap_err()
        .message,
        "Credential does not match the task identity"
    );
    w.check(
        &[("PACER_RUN_GRANT", live.as_str()), ("PACER_TASK_ID", STEP)],
        "run.get",
        json!({"id": "r-live"}),
    )
    .unwrap();
}

#[test]
fn the_http_gate_names_a_dead_bearer_apart_from_a_refused_operation_in_the_store() {
    let w = World::new();
    let live = hex_token("pwg_", 1);
    w.grant(&live, PARENT, 1, NOW + 60.0, 0, "work", "");
    let ports = w.ports();
    assert!(
        http_grant_gate(
            &ports,
            &NoopGrant,
            &hex_token("pwg_", 9),
            "task.get",
            &json!({})
        )
        .is_none()
    );
    assert!(
        http_grant_gate(
            &ports,
            &NoopGrant,
            &hex_token("prg_", 9),
            "run.get",
            &json!({})
        )
        .is_none()
    );
    assert!(
        http_grant_gate(
            &ports,
            &NoopGrant,
            &hex_token("pet_", 9),
            "dispatch.enforcement.denied",
            &json!({})
        )
        .is_none()
    );
    assert!(matches!(
        http_grant_gate(&ports, &NoopGrant, &live, "client.list", &json!({})),
        Some(Err(_))
    ));
    assert!(matches!(
        http_grant_gate(&ports, &NoopGrant, &live, "task.delegate", &json!({})),
        Some(Err(e)) if e.message == EXECUTOR_DELEGATE_ERROR
    ));
}
