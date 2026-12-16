#![allow(clippy::unwrap_used)]
//! S1.1 scenarios: the Rust task store owns `tasks.db` with the core off.
//!
//! F1: the first core-off start imports a TypeScript home once and never touches its JSON.
//! F1 (B1): a lost `tasks.db` stops the start until the explicit recovery rebuilds it.
//! F3: an import killed part-way completes on the next start, without loss or duplicates.
//! W8 (read part): `task.list`, `task.get` and `task.log` answer natively, on a fresh home too.
//! K2 (restore part): `task.prune` archives a reviewed, settled task and `task.restore` undoes it.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

fn id(n: usize) -> String {
    format!("t-20261029-100000-{n:04x}")
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// A task record as the TypeScript store writes it.
fn record(sb: &Sandbox, n: usize, rev: i64, state: &str) -> Value {
    let created = now() - 3_600.0;
    let mut task = json!({
        "id": id(n), "rev": rev, "state": state, "createdAt": created,
        "brief": {"repo": sb.repo(), "goal": format!("goal {n}")},
        "attempts": [], "executor": "codex",
    });
    if state != "queued" && state != "running" {
        task["settledAt"] = json!(created + 60.0);
        task["attempts"] = json!([{"startedAt": created, "endedAt": created + 60.0}]);
    }
    task
}

fn put(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

/// Every file under `dir` with its bytes and mtime.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            } else {
                let modified = entry.metadata().unwrap().modified().unwrap();
                out.push((entry.path(), fs::read(entry.path()).unwrap(), modified));
            }
        }
    }
    out.sort();
    out
}

fn result(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn listed(sb: &Sandbox, service: &Service) -> Vec<String> {
    let list = result(sb, service, "task.list", json!({"all": true, "limit": 200}));
    let tasks = list
        .get("tasks")
        .or(Some(&list))
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("task.list shape: {list}"));
    let mut ids: Vec<String> = tasks
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

fn marker(sb: &Sandbox) -> Value {
    serde_json::from_slice(&fs::read(sb.pacer_home().join("state/json-import.json")).unwrap())
        .unwrap()
}

#[test]
fn f1_the_first_core_off_start_imports_a_typescript_home_once() {
    let sb = off();
    let home = sb.pacer_home();
    // tasks.db as a TypeScript release left it: rev 2 of task 1, rev 1 of task 2, unversioned.
    {
        let mut store = pacer_store::TaskStore::open(&home).unwrap();
        store.insert(&record(&sb, 1, 2, "running"), 1.0).unwrap();
        store.insert(&record(&sb, 2, 1, "queued"), 1.0).unwrap();
        let db = store.connection().unwrap();
        db.execute_batch("PRAGMA user_version=0").unwrap();
        fs::remove_file(home.join("state/json-import.json")).unwrap();
    }
    // The JSON copies: task 1 is newer in JSON, task 3 exists only in JSON with a run
    // directory, task 4 only in the archive, and one copy is corrupt.
    let mut one = record(&sb, 1, 3, "done");
    one["label"] = json!("from json");
    put(&home.join(format!("tasks/{}.json", id(1))), &one);
    put(
        &home.join(format!("tasks/{}.json", id(2))),
        &record(&sb, 2, 1, "queued"),
    );
    let run = home.join("runs").join(id(3));
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("stdout"), "hello from the run\n").unwrap();
    fs::write(run.join("stderr"), "").unwrap();
    let mut three = record(&sb, 3, 4, "done");
    three["run"] = json!({"dir": run});
    put(&home.join(format!("tasks/{}.json", id(3))), &three);
    let mut four = record(&sb, 4, 2, "done");
    four["archived"] = json!(true);
    put(
        &home.join(format!("archive/2026-10/{0}/{0}.json", id(4))),
        &four,
    );
    fs::write(home.join(format!("tasks/{}.json", id(5))), b"{\"id\": ").unwrap();
    let (tasks, archive) = (
        snapshot(&home.join("tasks")),
        snapshot(&home.join("archive")),
    );

    let service = sb.serve();
    let ids = listed(&sb, &service);
    for n in [1, 2, 3] {
        assert!(ids.contains(&id(n)), "task {n} missing from {ids:?}");
    }
    let detail = result(&sb, &service, "task.get", json!({"id": id(1)}));
    assert_eq!(detail["state"], "done", "{detail}");
    let log = result(&sb, &service, "task.log", json!({"id": id(3)}));
    assert_eq!(log["stdout"], "hello from the run\n", "{log}");
    assert_eq!(log["done"], true);
    let mark = marker(&sb);
    assert_eq!(
        (&mark["files"], &mark["corrupt"]),
        (&json!(5), &json!([format!("tasks/{}.json", id(5))])),
        "{mark}"
    );
    drop(service);
    assert_eq!(
        snapshot(&home.join("tasks")),
        tasks,
        "the import changed tasks/"
    );
    assert_eq!(
        snapshot(&home.join("archive")),
        archive,
        "the import changed archive/"
    );

    // A second start never reads JSON again, even when a copy changes.
    let first = fs::read(home.join("state/json-import.json")).unwrap();
    put(
        &home.join(format!("tasks/{}.json", id(1))),
        &record(&sb, 1, 9, "failed"),
    );
    let service = sb.serve();
    let detail = result(&sb, &service, "task.get", json!({"id": id(1)}));
    assert_eq!(detail["state"], "done", "{detail}");
    assert_eq!(
        fs::read(home.join("state/json-import.json")).unwrap(),
        first
    );
    assert!(!sb.marker_present());
}

/// After the import, a lost `tasks.db` stops the core-off start instead of
/// rebuilding from the JSON frozen at the cutover (which would bring finished
/// tasks back as queued or running). The explicit recovery
/// (`pacer store recover`) refuses while the service runs, then rebuilds the
/// database with live tasks stopped, and the next start serves it. The refusal
/// names both the backup restore and that command.
#[test]
fn f1_a_lost_database_stops_the_start_until_it_is_recovered() {
    let sb = off();
    let home = sb.pacer_home();
    put(
        &home.join(format!("tasks/{}.json", id(1))),
        &record(&sb, 1, 1, "running"),
    );
    put(
        &home.join(format!("tasks/{}.json", id(2))),
        &record(&sb, 2, 2, "done"),
    );
    let first = {
        let service = sb.serve();
        assert_eq!(listed(&sb, &service), vec![id(1), id(2)]);
        let first = fs::read(home.join("state/json-import.json")).unwrap();
        // The database is lost while the service still runs: the recovery
        // refuses, because the service owns the home.
        for name in ["tasks.db", "tasks.db-wal", "tasks.db-shm"] {
            let _ = fs::remove_file(home.join("state").join(name));
        }
        // Name the service's own port: the default one may belong to a real pacer.
        let port = service.port.to_string();
        let refused = sb.cli_with_env(&[("PACER_PORT", &port)], &["store", "recover"]);
        assert_eq!(
            refused.code, 1,
            "recover ran while the service owned the home"
        );
        assert!(
            refused.stderr.contains("pacer is running"),
            "{}",
            refused.stderr
        );
        first
    };
    for name in ["tasks.db", "tasks.db-wal", "tasks.db-shm"] {
        let _ = fs::remove_file(home.join("state").join(name));
    }
    let refused = sb.cli(&["serve", "--port", "0"]);
    assert_ne!(refused.code, 0, "serve started on a lost database");
    assert!(
        refused
            .stderr
            .contains("restore state/tasks.db from a backup")
            && refused.stderr.contains("`pacer store recover`")
            && !refused.stderr.contains("pacer-store-recover"),
        "{}",
        refused.stderr
    );

    // The recovery refuses a database that records the import, so its
    // success also shows the refused start imported nothing.
    // The stopped service's home still has its token; point the CLI at a port nothing answers on
    // (the default one may belong to a real pacer on this machine).
    let idle = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let idle = idle.to_string();
    let recovered = sb.cli_with_env(&[("PACER_PORT", &idle)], &["store", "recover"]);
    assert_eq!(recovered.code, 0, "{}", recovered.stderr);
    assert!(
        recovered.stderr.contains("not touched"),
        "{}",
        recovered.stderr
    );
    assert!(
        recovered.stdout.contains(
            "recovered 2 task rows from 2 JSON copies (2 imported, 0 corrupt); stopped 1 queued or running tasks"
        ),
        "{}",
        recovered.stdout
    );
    let again = sb.cli_with_env(&[("PACER_PORT", &idle)], &["store", "recover"]);
    assert_eq!(again.code, 1, "a second recovery ran");
    assert!(
        again.stderr.contains("nothing to recover"),
        "{}",
        again.stderr
    );
    assert_eq!(
        fs::read(home.join("state/json-import.json")).unwrap(),
        first
    );
    let service = sb.serve();
    let one = result(&sb, &service, "task.get", json!({"id": id(1)}));
    assert_eq!(one["state"], "stopped", "{one}");
    let two = result(&sb, &service, "task.get", json!({"id": id(2)}));
    assert_eq!(two["state"], "done", "{two}");
    assert!(!sb.marker_present());
}

#[cfg(feature = "test-seams")]
#[test]
fn f3_an_import_killed_part_way_completes_on_the_next_start() {
    let mut sb = off();
    let home = sb.pacer_home();
    for n in 0..150 {
        put(
            &home.join(format!("tasks/{}.json", id(n))),
            &record(&sb, n, 1 + (n % 3) as i64, "queued"),
        );
    }
    let tasks = snapshot(&home.join("tasks"));
    // The seam aborts the service after 70 rows: one batch of 64 has committed.
    sb.set_env("PACER_TEST_SEAM_IMPORT_ABORT_AFTER", "70");
    let crashed = sb.cli(&["serve", "--port", "0"]);
    assert_eq!(crashed.code, -1, "serve was not killed: {}", crashed.stderr);
    assert!(
        !home.join("state/json-import.json").exists(),
        "marker written before the import finished"
    );
    sb.set_env("PACER_TEST_SEAM_IMPORT_ABORT_AFTER", "");
    let service = sb.serve();
    let ids = listed(&sb, &service);
    let expected: Vec<String> = (0..150).map(id).collect();
    assert_eq!(ids, expected, "lost or duplicated tasks");
    let mark = marker(&sb);
    assert_eq!(mark["files"], 150, "{mark}");
    assert_eq!(snapshot(&home.join("tasks")), tasks);
}

#[test]
fn w8_reads_answer_natively_on_a_fresh_home() {
    let sb = off();
    let service = sb.serve();
    assert!(listed(&sb, &service).is_empty());
    let reply = sb.http(&service, "task.log", json!({"id": id(7)}));
    assert_eq!(
        reply.json()["error"]["code"],
        "unknown_task",
        "{}",
        reply.body
    );
    let reply = sb.http(&service, "task.get", json!({"id": id(7)}));
    assert_eq!(reply.json()["error"]["code"], "not_found", "{}", reply.body);
    // A fresh home gains a database and the import record, never a tasks/ directory.
    assert!(!sb.pacer_home().join("tasks").exists());
    assert_eq!(marker(&sb)["files"], 0);
    let mut rpc = sb.stdio();
    let hello = rpc.call("hello", json!({"protocol": 3}));
    assert_eq!(hello["result"]["protocol"], "3.0.0", "{hello}");
    let list = rpc.call("task.list", json!({}));
    assert!(list.get("error").is_none(), "{list}");
    assert_eq!(rpc.finish(), Some(0));
    assert!(!sb.marker_present());
}

#[test]
fn w8_task_reads_answer_over_http_and_stdio() {
    let sb = off();
    let home = sb.pacer_home();
    let run = home.join("runs").join(id(1));
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("stdout"), "line one\nline two\n").unwrap();
    fs::write(run.join("stderr"), "warn\n").unwrap();
    let mut task = record(&sb, 1, 3, "done");
    task["run"] = json!({"dir": run});
    task["worktree"] = json!(sb.repo());
    task["baseBranch"] = json!("main");
    put(&home.join(format!("tasks/{}.json", id(1))), &task);
    let service = sb.serve();
    assert_eq!(listed(&sb, &service), vec![id(1)]);
    let detail = result(&sb, &service, "task.get", json!({"id": id(1)}));
    assert_eq!(detail["id"], id(1));
    assert_eq!(detail["derived"]["retryOptions"], "cached", "{detail}");
    assert!(detail.get("current_attempt").is_none());
    let log = result(&sb, &service, "task.log", json!({"id": id(1)}));
    assert_eq!(
        (log["stdout"].as_str(), log["stderr"].as_str()),
        (Some("line one\nline two\n"), Some("warn\n"))
    );
    let next = log["next"]["stdout"].as_u64().unwrap();
    let tail = result(
        &sb,
        &service,
        "task.log",
        json!({"id": id(1), "stdout": next}),
    );
    assert_eq!(tail["stdout"], "");
    let diff = result(&sb, &service, "task.diff", json!({"id": id(1)}));
    assert!(diff.is_object(), "{diff}");
    let mut rpc = sb.stdio();
    let hello = rpc.call("hello", json!({"protocol": 3}));
    assert_eq!(hello["result"]["protocol"], "3.0.0", "{hello}");
    let log = rpc.call("task.log", json!({"id": id(1)}));
    assert_eq!(log["result"]["stdout"], "line one\nline two\n", "{log}");
    let detail = rpc.call("task.get", json!({"id": id(1)}));
    assert_eq!(detail["result"]["id"], id(1), "{detail}");
    assert_eq!(rpc.finish(), Some(0));
    assert!(!sb.marker_present());
}

#[test]
fn k2_prune_archives_a_reviewed_settled_task_and_restore_reverses_it() {
    let sb = off();
    let home = sb.pacer_home();
    let settled = now() - 15.0 * 86_400.0;
    let mut task = record(&sb, 1, 2, "done");
    task["createdAt"] = json!(settled - 60.0);
    task["settledAt"] = json!(settled);
    task["attempts"] = json!([{"startedAt": settled - 60.0, "endedAt": settled}]);
    task["review"] = json!({"at": settled + 60.0});
    put(&home.join(format!("tasks/{}.json", id(1))), &task);
    // A recent task stays.
    put(
        &home.join(format!("tasks/{}.json", id(2))),
        &record(&sb, 2, 1, "done"),
    );
    let service = sb.serve();

    let dry = result(&sb, &service, "task.prune", json!({"dry_run": true}));
    assert_eq!(dry["tasks"].as_array().map(Vec::len), Some(1), "{dry}");
    let pruned = result(&sb, &service, "task.prune", json!({}));
    let names: Vec<&str> = pruned["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert_eq!(names, vec![id(1).as_str()], "{pruned}");
    let archived = result(&sb, &service, "task.get", json!({"id": id(1)}));
    assert_eq!(archived["archived"], true, "{archived}");

    let restored = result(&sb, &service, "task.restore", json!({"id": id(1)}));
    assert_eq!(restored["task_id"], id(1), "{restored}");
    let detail = result(&sb, &service, "task.get", json!({"id": id(1)}));
    assert_ne!(detail["archived"], true, "{detail}");
    assert_eq!(detail["state"], "done");
    assert!(!sb.marker_present());
}

/// `pacer store recover` only rebuilds a home in the lost-database state (the import marker
/// exists, the database lacks the import). A home with no marker is a fresh one or one the
/// TypeScript core owns: nothing is created, imported or stopped there.
#[test]
fn store_recover_refuses_a_home_with_no_import_record() {
    let sb = off();
    let home = sb.pacer_home();
    put(
        &home.join(format!("tasks/{}.json", id(1))),
        &record(&sb, 1, 1, "running"),
    );
    // JSON copies only: no database, no marker.
    let out = recover_on_idle_port(&sb);
    assert_eq!(out.code, 1, "{}{}", out.stdout, out.stderr);
    assert!(out.stderr.contains("nothing to recover"), "{}", out.stderr);
    assert!(
        !home.join("state/tasks.db").exists(),
        "a database was created"
    );
    assert!(!sb.marker_present());

    // A TypeScript-style database: no import version, a running row.
    fs::create_dir_all(home.join("state")).unwrap();
    let db = rusqlite::Connection::open(home.join("state/tasks.db")).unwrap();
    db.execute_batch("CREATE TABLE tasks(id TEXT PRIMARY KEY, state TEXT, record TEXT);")
        .unwrap();
    let task = record(&sb, 2, 1, "running");
    db.execute(
        "INSERT INTO tasks(id, state, record) VALUES (?1, 'running', ?2)",
        rusqlite::params![id(2), task.to_string()],
    )
    .unwrap();
    drop(db);
    let out = recover_on_idle_port(&sb);
    assert_eq!(out.code, 1, "{}{}", out.stdout, out.stderr);
    assert!(out.stderr.contains("nothing to recover"), "{}", out.stderr);
    let db = rusqlite::Connection::open(home.join("state/tasks.db")).unwrap();
    let (state, version): (String, i64) = (
        db.query_row("SELECT state FROM tasks", [], |r| r.get(0))
            .unwrap(),
        db.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap(),
    );
    assert_eq!((state.as_str(), version), ("running", 0));
    assert!(!sb.marker_present());
}

/// A delegated task never rebuilds the task store.
#[test]
fn store_recover_is_refused_to_an_executor_session() {
    let mut sb = off();
    sb.set_env("PACER_ROLE", "executor");
    let out = recover_on_idle_port(&sb);
    assert_eq!(out.code, 2, "{}{}", out.stdout, out.stderr);
    assert!(out.stderr.contains("PACER_ROLE=executor"), "{}", out.stderr);
}

/// A listener on the selected port that is not a pacer, and a pacer of another home, never block
/// the recovery of this one: only a service that accepts this home's token does.
#[test]
fn store_recover_ignores_a_service_that_is_not_this_homes() {
    let sb = off();
    let home = sb.pacer_home();
    put(
        &home.join(format!("tasks/{}.json", id(1))),
        &record(&sb, 1, 1, "running"),
    );
    // Import once (a service start), then lose the database.
    drop(sb.serve());
    for name in ["tasks.db", "tasks.db-wal", "tasks.db-shm"] {
        let _ = fs::remove_file(home.join("state").join(name));
    }
    assert!(home.join("token").exists(), "the service left no token");

    // A non-pacer listener on the selected port.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let out = sb.cli_with_env(&[("PACER_PORT", &port)], &["store", "recover"]);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    drop(listener);

    // Another home's pacer on the selected port: lose the database again and recover.
    let other = off();
    let service = other.serve();
    for name in ["tasks.db", "tasks.db-wal", "tasks.db-shm"] {
        let _ = fs::remove_file(home.join("state").join(name));
    }
    let port = service.port.to_string();
    let out = sb.cli_with_env(&[("PACER_PORT", &port)], &["store", "recover"]);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
}

/// `store recover` with `PACER_PORT` on a port nothing listens on, so a test never reaches the
/// default port (a real pacer may answer there).
fn recover_on_idle_port(sb: &Sandbox) -> pacer_acceptance::Output {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    sb.cli_with_env(&[("PACER_PORT", &port)], &["store", "recover"])
}
