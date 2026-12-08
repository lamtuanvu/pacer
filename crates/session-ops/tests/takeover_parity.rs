//! Replays `test/fixtures/sessions/takeover-parity.json` through native takeover admission.
#![allow(clippy::unwrap_used)]

use pacer_foundation::Ctx;
use pacer_foundation::api::Code;
use pacer_session_ops::lifecycle::{Admission, AdmitExtras, admit_with};
use pacer_sessions::framing::{LogHeader, encode_header};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;

const TASK: &str = "t-20231114-010203-beef";

fn golden_rows() -> Vec<Value> {
    serde_json::from_str(include_str!(
        "../../../test/fixtures/sessions/takeover-parity.json"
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
    if let Some(files) = seed["files"].as_array() {
        for entry in files {
            let rel = entry[0].as_str().unwrap();
            let body = entry[1].as_str().unwrap();
            let path = home.join(rel);
            if let Some(parent) = path.parent() {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .unwrap();
            }
            let bytes = if body == "header-placeholder" {
                encode_header(&LogHeader {
                    cols: 80,
                    rows: 24,
                    started_at: 0.0,
                    generation: 0,
                    output_offset: None,
                })
                .unwrap()
            } else {
                body.as_bytes().to_vec()
            };
            fs::write(path, bytes).unwrap();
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
                .unwrap_or("1"),
        );
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&workdir)
            .unwrap();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&run_dir)
            .unwrap();
        let mut task_row = task.clone();
        if let Some(brief) = task_row.get_mut("brief") {
            brief["repo"] = Value::String(workdir.to_string_lossy().into_owned());
        }
        if let Some(run) = task_row.get_mut("run") {
            run["workdir"] = Value::String(workdir.to_string_lossy().into_owned());
            run["dir"] = Value::String(run_dir.to_string_lossy().into_owned());
            if run.get("mode").is_none() {
                run["mode"] = Value::String("current".into());
            }
            if run.get("logFile").is_none() {
                run["logFile"] = Value::String(run_dir.join("log").to_string_lossy().into_owned());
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
}

fn ctx_for(dir: &tempfile::TempDir) -> Ctx {
    let mut env = HashMap::new();
    env.insert("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into());
    Ctx::with(
        dir.path().into(),
        dir.path().join(".pacer"),
        env,
        1_700_000_000.0,
    )
}

#[test]
fn takeover_parity_goldens() {
    for row in golden_rows() {
        let name = row["name"].as_str().unwrap();
        let op = row["op"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        seed_row(&row, &dir);
        let ctx = ctx_for(&dir);
        let params = row["params"].clone();
        let by = row
            .get("extras")
            .and_then(|extras| extras.get("by"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let extras = AdmitExtras { hand_back_by: by };
        let outcome = admit_with(&ctx, op, &params, &extras);
        if row["ok"].as_bool() == Some(true) {
            let got = match outcome {
                Ok(Admission::Native(value)) => value,
                other => panic!("{name}: expected native admission, got {other:?}"),
            };
            let expect = row.get("result").unwrap();
            assert!(json_eq(&got, expect), "{name}: got {got} expected {expect}");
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
