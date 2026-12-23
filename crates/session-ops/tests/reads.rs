//! Replays `test/fixtures/sessions/session-reads-parity.json` through native session read admission.
#![allow(clippy::unwrap_used)]

use pacer_foundation::Ctx;
use pacer_foundation::api::Code;
use pacer_session_ops::{
    conversation,
    lifecycle::{self, Admission},
};
use rusqlite::Connection;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

const TASK: &str = "t-20261027-120000-abcd";
const GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test/fixtures/sessions/session-reads-parity.json"
);

fn golden_rows() -> Vec<Value> {
    serde_json::from_str(include_str!(
        "../../../test/fixtures/sessions/session-reads-parity.json"
    ))
    .unwrap()
}

fn code_name(code: Code) -> &'static str {
    match code {
        Code::InvalidInput => "invalid_input",
        Code::UnknownTask => "unknown_task",
        Code::Conflict => "conflict",
        Code::NotAllowed => "not_allowed",
        Code::NotFound => "not_found",
        Code::Internal => "internal",
        Code::Unavailable => "unavailable",
        other => panic!("unexpected code {other:?}"),
    }
}

fn json_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| json_eq(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| json_eq(value, other)))
        }
        _ => left == right,
    }
}

/// S5.5 drops session protocol 1.0/1.1 (drop-list item 1): the TypeScript golden negotiates
/// minor 1 with an unversioned host, Rust negotiates nothing and calls that host unsupported.
fn session_1_2_only(mut expect: Value) -> Value {
    if expect.get("sessionMinor").and_then(Value::as_u64) == Some(1)
        && let Some(map) = expect.as_object_mut()
    {
        map.remove("sessionMinor");
        if let Some(view) = map.get_mut("hostVersion") {
            view["supported"] = Value::Bool(false);
        }
    }
    expect
}

fn strip_volatile(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(strip_volatile).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, entry) in map {
                if key == "createdAt" || key == "modified" || key == "ownerTask" {
                    continue;
                }
                // Host-detected attach targets (Terminal.app / $TMUX) vary by CI OS.
                let next = if key == "targets" {
                    Value::Array(
                        entry
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|target| !matches!(target.as_str(), Some("terminal" | "tmux")))
                            .cloned()
                            .collect(),
                    )
                } else if key == "cwd" {
                    if entry.as_str().is_some_and(|cwd| cwd.ends_with("/repo")) {
                        Value::String("repo".into())
                    } else {
                        strip_volatile(entry)
                    }
                } else {
                    strip_volatile(entry)
                };
                out.insert(key.clone(), next);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn seed_row(row: &Value, dir: &tempfile::TempDir) {
    let home = dir.path();
    let pacer_home = home.join(".pacer");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&pacer_home)
        .unwrap();
    let Some(seed) = row.get("seed") else {
        return;
    };
    if let Some(chmods) = seed["chmod"].as_array() {
        for entry in chmods {
            let path = home.join(entry[0].as_str().unwrap());
            fs::set_permissions(
                &path,
                fs::Permissions::from_mode(entry[1].as_u64().unwrap() as u32),
            )
            .unwrap();
        }
    }
    if let Some(files) = seed["files"].as_array() {
        for file in files {
            let rel = file[0].as_str().unwrap();
            let body = file[1].as_str().unwrap();
            let path = home.join(rel);
            if let Some(parent) = path.parent() {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .unwrap();
            }
            fs::write(path, body).unwrap();
        }
    }
    if let Some(task) = seed.get("task") {
        let workdir = home.join(
            task["run"]
                .get("workdir")
                .and_then(Value::as_str)
                .unwrap_or("repo"),
        );
        let run_dir = pacer_home.join("runs").join(TASK).join(
            task["run"]
                .get("runDir")
                .and_then(Value::as_str)
                .unwrap_or("2"),
        );
        let mut task_row = task.clone();
        if let Some(brief) = task_row.get_mut("brief") {
            brief["repo"] = Value::String(workdir.to_string_lossy().into_owned());
        }
        if task_row.get("worktree").and_then(Value::as_str) == Some("repo") {
            task_row["worktree"] = Value::String(workdir.to_string_lossy().into_owned());
        }
        if let Some(run) = task_row.get_mut("run") {
            run["workdir"] = Value::String(workdir.to_string_lossy().into_owned());
            run["dir"] = Value::String(run_dir.to_string_lossy().into_owned());
            if run.get("mode").is_none() && run.get("runDir").is_some() {
                run["mode"] = Value::String("current".into());
            }
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(pacer_home.join("tasks"))
            .unwrap();
        fs::write(
            pacer_home.join("tasks").join(format!("{TASK}.json")),
            serde_json::to_vec(&task_row).unwrap(),
        )
        .unwrap();
        let mut store = pacer_store::TaskStore::open(&pacer_home).unwrap();
        store.reconcile_json().unwrap();
    }
    if let (Some(agent_id), Some(record)) = (
        seed.get("agentId").and_then(Value::as_str),
        seed.get("agentRecord"),
    ) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(pacer_home.join("state"))
            .unwrap();
        let db_path = pacer_home.join("state/tasks.db");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_sessions (
                id TEXT PRIMARY KEY,
                task TEXT NOT NULL,
                request_id TEXT NOT NULL UNIQUE,
                payload TEXT NOT NULL,
                record TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS agent_session_revision(
                id INTEGER PRIMARY KEY CHECK(id=1),
                generation INTEGER NOT NULL
             );
             INSERT OR IGNORE INTO agent_session_revision VALUES(1,0);",
        )
        .unwrap();
        let mut stored = record.clone();
        if stored.get("cwd").and_then(Value::as_str) == Some("repo") {
            stored["cwd"] = Value::String(home.join("repo").to_string_lossy().into_owned());
        }
        db.execute(
            "INSERT INTO agent_sessions(id, task, request_id, payload, record) VALUES(?,?,?,?,?)",
            rusqlite::params![agent_id, TASK, "first", "{}", stored.to_string()],
        )
        .unwrap();
    }
}

/// The handler the front doors run for `op`: the conversation operations have their own.
#[allow(clippy::result_large_err)]
fn admit(
    ctx: &Ctx,
    op: &str,
    params: &Value,
) -> Result<Admission, pacer_foundation::api::CoreError> {
    let handler = match op {
        "session.draft.create" => conversation::draft_create,
        "session.file.read" => conversation::file_read,
        _ => return lifecycle::admit(ctx, op, params),
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(handler(ctx, params.clone()))
        .map(Admission::Native)
}

fn ctx_for(dir: &tempfile::TempDir) -> Ctx {
    let mut env = HashMap::new();
    env.insert("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into());
    Ctx::with(dir.path().into(), dir.path().join(".pacer"), env, 1.0)
}

#[test]
fn session_reads_parity_goldens() {
    assert!(Path::new(GOLDEN).is_file(), "missing {GOLDEN}");
    for row in golden_rows() {
        let name = row["name"].as_str().unwrap();
        let op = row["op"].as_str().unwrap();
        if op == "session.draft.create" {
            let dir = tempfile::tempdir().unwrap();
            let ctx = ctx_for(&dir);
            let outcome = admit(&ctx, op, &row["params"]);
            if row["ok"].as_bool() == Some(true) {
                let Admission::Native(result) = outcome.unwrap() else {
                    panic!("{name}: expected native draft");
                };
                assert!(
                    result
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
                    "{name}: {:?}",
                    result
                );
            } else {
                let err = outcome.unwrap_err();
                let expect = &row["error"];
                assert_eq!(
                    code_name(err.code),
                    expect["code"].as_str().unwrap(),
                    "{name}"
                );
                assert_eq!(err.message, expect["message"].as_str().unwrap(), "{name}");
            }
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        seed_row(&row, &dir);
        let ctx = ctx_for(&dir);
        let params = row["params"].clone();
        let outcome = admit(&ctx, op, &params);
        if row["ok"].as_bool() == Some(true) {
            let got = match outcome {
                Ok(Admission::Native(value)) => value,
                other => panic!("{name}: expected native admission, got {other:?}"),
            };
            let got = strip_volatile(&got);
            let expect = session_1_2_only(strip_volatile(row.get("result").unwrap()));
            assert!(
                json_eq(&got, &expect),
                "{name}: got {got} expected {expect}"
            );
        } else {
            let err = outcome.unwrap_err();
            let expect = &row["error"];
            assert_eq!(
                code_name(err.code),
                expect["code"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(err.message, expect["message"].as_str().unwrap(), "{name}");
        }
    }
}
