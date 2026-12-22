#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.16 step 5: the `dispatch` family through the real binary with the core off. The commands run
//! in process in a temporary home, in the order the TypeScript CLI ran them
//! (`test/fixtures/cli-dispatch`), and print what it printed; a second group runs against a
//! service, where work runs to the end on a stub agent. `launchctl` and `systemctl` are recording
//! stubs; no real agent or home is used.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Output, Sandbox, Service};
use pacer_lifecycle::{AdmissionState, work_grants};
use serde_json::{Value, json};
use std::fs;

const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";

fn home() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    let log = sb.scratch("service-manager-calls").join("calls.log");
    for tool in ["launchctl", "systemctl"] {
        sb.stub_script(
            tool,
            &format!(
                "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 0\n",
                log.display()
            ),
        );
    }
    sb
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

/// Whether two values have the same keys in the same order and the same types; a `null` on
/// either side matches anything (a field one side fills and the other leaves empty), and arrays
/// compare their first elements.
fn same_shape(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => true,
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y)
                    .all(|((kx, vx), (ky, vy))| kx == ky && same_shape(vx, vy))
        }
        (Value::Array(x), Value::Array(y)) => match (x.first(), y.first()) {
            (Some(x), Some(y)) => same_shape(x, y),
            _ => true,
        },
        (Value::Bool(_), Value::Bool(_))
        | (Value::Number(_), Value::Number(_))
        | (Value::String(_), Value::String(_)) => true,
        _ => false,
    }
}

/// Where a work id (`t-YYYYMMDD-HHMMSS-xxxx`) starts in `text`.
fn id_at(text: &str, at: usize) -> bool {
    let b = text.as_bytes();
    let ok = |from: usize, len: usize, digit: bool| {
        b.get(from..from + len).is_some_and(|s| {
            s.iter().all(|c| {
                if digit {
                    c.is_ascii_digit()
                } else {
                    c.is_ascii_hexdigit()
                }
            })
        })
    };
    b.get(at..at + 2) == Some(b"t-")
        && ok(at + 2, 8, true)
        && b.get(at + 10) == Some(&b'-')
        && ok(at + 11, 6, true)
        && b.get(at + 17) == Some(&b'-')
        && ok(at + 18, 4, false)
}

/// Names the work ids in `text` by the order they first appear (`$I1`, `$I2`) in `ids`.
fn name_ids(text: &str, ids: &mut Vec<String>) -> String {
    let mut out = String::new();
    let mut at = 0;
    while at < text.len() {
        if text.is_char_boundary(at) && id_at(text, at) {
            let id = &text[at..at + 22];
            let n = ids.iter().position(|i| i == id).unwrap_or_else(|| {
                ids.push(id.to_owned());
                ids.len() - 1
            });
            out.push_str(&format!("$I{}", n + 1));
            at += 22;
        } else {
            let ch = text[at..].chars().next().unwrap();
            out.push(ch);
            at += ch.len_utf8();
        }
    }
    out
}

/// Times (seconds since the epoch, with or without a fraction) are not comparable; whole numbers
/// below that stay.
fn timeless(value: &mut Value) {
    // The revision counts the changes the TypeScript command's own scheduling pass made too.
    if let Some(map) = value.as_object_mut() {
        map.remove("rev");
        if let Some(Value::Array(tasks)) = map.get_mut("tasks") {
            tasks.sort_by_key(|t| t["id"].as_str().unwrap_or("").to_owned());
        }
    }
    match value {
        Value::Number(n) => {
            if n.as_f64().is_some_and(|f| f >= 1.0e9 || (f.fract() != 0.0)) {
                *value = json!(0);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(timeless),
        Value::Object(map) => map.values_mut().for_each(timeless),
        _ => {}
    }
}

fn normal(text: &str, ids: &mut Vec<String>) -> String {
    let named = name_ids(text, ids);
    match serde_json::from_str::<Value>(&named) {
        Ok(mut json) => {
            timeless(&mut json);
            serde_json::to_string_pretty(&json).unwrap()
        }
        Err(_) => named,
    }
}

/// Cases that read what the status broker and the agents on the machine report; the second test
/// runs them again against a service.
const SERVICE_ONLY: [&str; 3] = ["preview", "preview json", "refresh"];

/// Output compared as JSON values, not text (the queue and the clocks of the TypeScript
/// command's own scheduling pass differ). The key order of a node's `options` is still compared.
const UNORDERED: [&str; 1] = ["tree json"];
const SHAPE_ONLY: [&str; 2] = ["events", "events after"];
/// Operation errors worded differently: what the native operation says instead.
const OP_WORDS: [(&str, &str); 1] = [("submit bad tier", "pacer: minTier: Invalid option")];

/// The text, the error text and the exit code the TypeScript CLI printed for the same commands.
#[test]
fn text_and_exit_codes_match_the_typescript_cli() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/cli-dispatch/ts-output.json"
    ))
    .unwrap();
    let mut sb = home();
    sb.set_env("PACER_API", "inprocess");
    let repo = sb.repo().to_string_lossy().into_owned();
    let mut ids: Vec<String> = Vec::new();
    let mut misses: Vec<String> = Vec::new();
    for case in oracle["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let args: Vec<String> = case["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                let a = a.as_str().unwrap();
                match a.strip_prefix("$I").and_then(|n| n.parse::<usize>().ok()) {
                    Some(n) => ids.get(n - 1).cloned().unwrap_or_else(|| "nope".into()),
                    None if a == "$REPO" => repo.clone(),
                    None => a.to_owned(),
                }
            })
            .collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let env: Vec<(String, String)> = case["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        for (key, value) in &env {
            sb.set_env(key, value);
        }
        let out = sb.cli(&args);
        for (key, _) in &env {
            sb.unset_env(key);
        }
        let stdout = name_ids(&out.stdout.replace(&repo, "$REPO"), &mut ids);
        let stderr = name_ids(&out.stderr.replace(&repo, "$REPO"), &mut ids);
        let mut bad = |what: &str, got: String, want: String| {
            if got != want {
                misses.push(format!("{name} {what}:\n  got:  {got}\n  want: {want}"));
            }
        };
        bad(
            "exit code",
            out.code.to_string(),
            case["code"].as_i64().unwrap().to_string(),
        );
        let words = OP_WORDS.iter().find(|(n, _)| *n == name);
        bad(
            "stderr",
            stderr.trim_end().to_owned(),
            words.map_or_else(
                || case["stderr"].as_str().unwrap().trim_end().to_owned(),
                |(_, said)| (*said).to_owned(),
            ),
        );
        let want = case["stdout"].as_str().unwrap();
        let mode = if SHAPE_ONLY.contains(&name) {
            "shape"
        } else {
            case["mode"].as_str().unwrap()
        };
        if name == "probe" {
            // The job's steps carry a detail here that the TypeScript job left out.
            let got: Value = serde_json::from_str(&stdout).unwrap();
            let want: Value = serde_json::from_str(want).unwrap();
            for key in ["kind", "target", "state", "error", "cancellable"] {
                if got["job"][key] != want["job"][key] {
                    misses.push(format!(
                        "{name} job.{key}: {} vs {}",
                        got["job"][key], want["job"][key]
                    ));
                }
            }
            continue;
        }
        if UNORDERED.contains(&name) {
            let got: Value = serde_json::from_str(&normal(&stdout, &mut ids.clone())).unwrap();
            let want: Value = serde_json::from_str(&normal(want, &mut ids.clone())).unwrap();
            if got != want {
                misses.push(format!("{name} stdout:\n  got:  {got}\n  want: {want}"));
            }
            let order = |v: &Value| v["nodes"][0]["options"].to_string();
            if order(&got) != order(&want) {
                misses.push(format!(
                    "{name} options key order:\n  got:  {}\n  want: {}",
                    order(&got),
                    order(&want)
                ));
            }
            continue;
        }
        match mode {
            "shape" => {
                let want: Value = serde_json::from_str(want).unwrap();
                match serde_json::from_str::<Value>(&stdout) {
                    Ok(got) => {
                        if !same_shape(&got, &want) {
                            misses.push(format!(
                                "{name} stdout shape:\n  got:  {got}\n  want: {want}"
                            ));
                        }
                    }
                    Err(e) => misses.push(format!("{name}: stdout is not JSON ({e}): {stdout}")),
                }
            }
            "head" => bad(
                "first line",
                stdout.lines().next().unwrap_or("").to_owned(),
                want.lines().next().unwrap_or("").to_owned(),
            ),
            _ => bad(
                "stdout",
                normal(&stdout, &mut ids.clone()),
                normal(want, &mut ids.clone()),
            ),
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
    quiet(&sb);
}

fn claude(sb: &Sandbox, scenario: &Scenario) {
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*|*--version*) PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
}

fn turns() -> Scenario {
    Scenario {
        turns: vec![
            vec![Act::text("first"), Act::ok("first result")],
            vec![Act::text("second"), Act::ok("second result")],
            vec![Act::text("third"), Act::ok("third result")],
        ],
        ..Scenario::default()
    }
}

/// A sandbox with a running service and a stub Claude agent, the CLI pointed at it.
fn running(scenario: &Scenario) -> (Sandbox, Service) {
    let mut sb = home();
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    claude(&sb, scenario);
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    (sb, service)
}

fn json_of(out: &Output) -> Value {
    serde_json::from_str(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {} / {}", out.stdout, out.stderr))
}

/// What a person with a service gets: the parts only it holds, and work that runs to the end.
#[test]
fn a_service_answers_the_machine_reads_as_in_process() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/cli-dispatch/ts-output.json"
    ))
    .unwrap();
    let (sb, service) = running(&turns());
    let repo = sb.repo().to_string_lossy().into_owned();
    for case in oracle["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        if !SERVICE_ONLY.contains(&name) {
            continue;
        }
        let args: Vec<String> = case["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                let a = a.as_str().unwrap();
                if a == "$REPO" {
                    repo.clone()
                } else {
                    a.to_owned()
                }
            })
            .collect();
        let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
        // The service has just refreshed on start: without `--force` a second refresh lands in
        // the backoff and answers differently, depending on timing.
        if name == "refresh" {
            args.push("--force");
        }
        let out = sb.cli(&args);
        assert_eq!(out.code, 0, "{name}: {}", out.stderr);
        assert!(out.stderr.is_empty(), "{name}: {}", out.stderr);
        let want = case["stdout"].as_str().unwrap();
        if case["mode"] == "head" {
            assert_eq!(out.stdout.lines().next(), want.lines().next(), "{name}");
            assert!(
                out.stdout.contains("\nPreview uses cached observations"),
                "{name}"
            );
        } else {
            let got = json_of(&out);
            let want: Value = serde_json::from_str(want).unwrap();
            assert!(same_shape(&got, &want), "{name}:\n{got}\n{want}");
        }
    }
    drop(service);
    quiet(&sb);
}

#[test]
fn work_runs_to_the_end_and_is_reviewed_through_the_cli() {
    let (sb, service) = running(&turns());
    // Strict work launches only on a certificate the host observed (A3c).
    let certified = sb.certify(&service, "claude-code");
    assert_eq!(
        certified.code, 0,
        "{}{}",
        certified.stdout, certified.stderr
    );
    let repo = sb.repo().to_string_lossy().into_owned();
    let out = sb.cli(&[
        "dispatch",
        "submit",
        "--repo",
        &repo,
        "--goal",
        "write a note",
    ]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let id = json_of(&out)["task_id"].as_str().unwrap().to_owned();
    // The wait is longer than the client's usual 15 s, and returns when the work settles.
    let waited = sb.cli(&["dispatch", "wait", "--id", &id, "--timeout", "60"]);
    assert_eq!(waited.code, 0, "{}", waited.stderr);
    assert_eq!(json_of(&waited)["state"], "done");
    let tree = sb.cli(&["dispatch", "tree", "--id", &id]);
    assert_eq!(
        tree.stdout,
        format!("{id} done write a note\nTotal 1, running 0, queued 0\n")
    );
    let events = json_of(&sb.cli(&["dispatch", "events", "--id", &id]));
    assert_eq!(events["events"][0]["kind"], "work.created");
    let after = events["next"].as_i64().unwrap();
    let rest = json_of(&sb.cli(&[
        "dispatch",
        "events",
        "--id",
        &id,
        "--after",
        &after.to_string(),
    ]));
    assert_eq!(rest["events"], json!([]));
    // The revision is read from the tree when none is given.
    let reviewed = sb.cli(&[
        "dispatch", "review", "--id", &id, "--accept", "--note", "fine",
    ]);
    assert_eq!(reviewed.code, 0, "{}", reviewed.stderr);
    assert_eq!(json_of(&reviewed)["task"]["review"]["accepted"], true);
    let again = sb.cli(&["dispatch", "review", "--id", &id, "--accept"]);
    assert_eq!(again.code, 2, "{}", again.stdout);
    assert!(again.stderr.starts_with("pacer: "), "{}", again.stderr);
    let listed = json_of(&sb.cli(&["dispatch", "list", "--state", "done"]));
    assert_eq!(listed["tasks"][0]["id"], id.as_str());
    let analytics = json_of(&sb.cli(&["dispatch", "analytics", "--repo", &repo]));
    assert_eq!(analytics["totalReviews"], 1, "{analytics}");
    // A stale revision is refused, and so is a stop of work that is over.
    let stale = sb.cli(&["dispatch", "stop", "--id", &id, "--expect-rev", "1"]);
    assert_eq!(stale.code, 2);
    assert!(stale.stdout.is_empty());
    drop(service);
    quiet(&sb);
}

#[test]
fn a_work_grant_delegates_waits_for_and_stops_a_child() {
    let mut sb = home();
    sb.set_env("PACER_API", "inprocess");
    let repo = sb.repo().to_string_lossy().into_owned();
    let out = sb.cli(&[
        "dispatch",
        "submit",
        "--repo",
        &repo,
        "--goal",
        "lead",
        "--allow-delegation",
    ]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let root = json_of(&out)["task_id"].as_str().unwrap().to_owned();
    set_running(&sb, &root);
    let token = grant(&sb, &root);
    sb.unset_env("PACER_API");
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    sb.set_env("PACER_WORK_GRANT", &token);
    let child = sb.cli(&[
        "dispatch",
        "child",
        "--goal",
        "one test",
        "--request-id",
        "c-1",
        "--title",
        "child",
    ]);
    assert_eq!(child.code, 0, "{}", child.stderr);
    let child_id = json_of(&child)["task_id"].as_str().unwrap().to_owned();
    // The same request key is the same child.
    let again = sb.cli(&[
        "dispatch",
        "child",
        "--goal",
        "one test",
        "--request-id",
        "c-1",
        "--title",
        "child",
    ]);
    assert_eq!(again.code, 0, "{}", again.stderr);
    assert_eq!(json_of(&again)["task_id"], child_id.as_str());
    let tree = sb.cli(&["dispatch", "tree", "--id", &root]);
    assert_eq!(tree.code, 0, "{}", tree.stderr);
    assert!(
        tree.stdout.contains(&format!("  {child_id} queued child")),
        "{}",
        tree.stdout
    );
    // Nothing else a grant could reach: not the operator's reads, not its own wait.
    let own = sb.cli(&["dispatch", "wait", "--id", &root, "--timeout", "1"]);
    assert_eq!(own.code, 2, "{}", own.stdout);
    let rev = json_of(&sb.cli(&["dispatch", "tree", "--id", &root, "--json"]))["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["taskId"] == child_id.as_str())
        .unwrap()["rev"]
        .to_string();
    let stopped = sb.cli(&["dispatch", "stop", "--id", &child_id, "--expect-rev", &rev]);
    assert_eq!(stopped.code, 0, "{}", stopped.stderr);
    assert_eq!(json_of(&stopped)["state"], "stopped");
    let waited = sb.cli(&["dispatch", "wait", "--id", &child_id, "--timeout", "30"]);
    assert_eq!(waited.code, 0, "{}", waited.stderr);
    assert_eq!(json_of(&waited)["state"], "stopped");
    drop(service);
    quiet(&sb);
}

fn set_running(sb: &Sandbox, id: &str) {
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{}", e.0));
    state
        .tasks
        .update_current(id, now(), |task| {
            task["state"] = json!("running");
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{e}"));
}

fn grant(sb: &Sandbox, id: &str) -> String {
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{}", e.0));
    let db = state.tasks.connection().unwrap_or_else(|e| panic!("{e}"));
    work_grants::issue_work_grant(db, id, 1, now()).unwrap_or_else(|e| panic!("{}", e.message))
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// With no service: a preview, a refresh, a route explanation and a usage refresh read through
/// the status runtime the command builds, as the TypeScript commands did.
#[test]
fn reads_that_need_status_run_in_process_with_no_service() {
    let mut sb = home();
    sb.set_env("PACER_API", "inprocess");
    let repo = sb.repo().to_string_lossy().into_owned();
    let preview = sb.cli(&["dispatch", "preview", "--repo", &repo, "--goal", "x"]);
    assert_eq!(preview.code, 0, "{}", preview.stderr);
    assert!(
        preview.stdout.starts_with("Engine: ladder@1 (valid)\n"),
        "{}",
        preview.stdout
    );
    let refreshed = sb.cli(&["dispatch", "refresh"]);
    assert_eq!(refreshed.code, 0, "{}", refreshed.stderr);
    // Unmetered accounts with no agent report known health and usage, as TypeScript does: `ok`,
    // no error (`state: partial` came from a status stamped after the refresh's own clock).
    let refresh: Value = serde_json::from_str(&refreshed.stdout).unwrap();
    assert_eq!(refresh["state"], "ok", "{}", refreshed.stdout);
    assert_eq!(refresh["errors"], 0, "{}", refreshed.stdout);
    assert_eq!(refresh["known"], 4, "{}", refreshed.stdout);
    assert_eq!(refresh["observations"], 16, "{}", refreshed.stdout);
    let explained = sb.cli(&[
        "route",
        "--explain",
        "--repo",
        &repo,
        "--goal",
        "x",
        "--json",
    ]);
    assert_eq!(explained.code, 0, "{}", explained.stderr);
    assert!(
        explained.stdout.contains("\"schemaVersion\""),
        "{}",
        explained.stdout
    );
    let via = sb.cli(&[
        "route",
        "--explain",
        "--repo",
        &repo,
        "--goal",
        "x",
        "--via",
        "dispatch",
    ]);
    assert_eq!(via.code, 0, "{}", via.stderr);
    let usage = sb.cli(&["limits", "refresh"]);
    assert_eq!(usage.code, 0, "{} {}", usage.stdout, usage.stderr);
    quiet(&sb);
}
