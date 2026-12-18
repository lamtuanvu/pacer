#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.16 step 3: `review`, `task request-review`, `dismiss`, `answer`, `send`, `tasks prune`
//! and `tasks restore` through the real binary with the core off, against a running service
//! (stub Claude agent, real attempt runner) in a temporary home on its own port. `launchctl` and
//! `systemctl` are recording stubs; no real agent or home is used.
use pacer_acceptance::stubs::claude::{Act, Scenario};
use pacer_acceptance::{Opts, Output, Sandbox, Service};
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const STRATEGY: &str = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const WAIT: Duration = Duration::from_secs(90);

fn home() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    // Select the attempt runner; the default under test-seams only records launches.
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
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
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    sb
}

fn claude(sb: &Sandbox, scenario: &Scenario) {
    let file = sb.scratch("claude-scenario").join("scenario.json");
    fs::write(&file, scenario.to_json().to_string()).unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script(
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  *stream-json*) PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n  *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",
            file.display(),
            env!("CARGO_BIN_EXE_pacer-stub-claude")
        ),
    );
}

/// One run that finishes, then a second turn for a resumed or retried one.
fn two_turns() -> Scenario {
    Scenario {
        turns: vec![
            vec![Act::text("first"), Act::ok("first result")],
            vec![Act::text("second"), Act::ok("second result")],
            vec![Act::text("third"), Act::ok("third result")],
        ],
        ..Scenario::default()
    }
}

fn asking() -> Scenario {
    Scenario {
        turns: vec![vec![
            Act::tool(
                "AskUserQuestion",
                json!({"questions": [{"question": "Which database?"}]}),
            ),
            Act::text("going on"),
            Act::ok("finished after the answer"),
        ]],
        ..Scenario::default()
    }
}

/// A sandbox with a running service, the CLI pointed at it.
fn running(scenario: &Scenario) -> (Sandbox, Service) {
    let mut sb = home();
    claude(&sb, scenario);
    let service = sb.serve();
    sb.set_env("PACER_PORT", &service.port.to_string());
    (sb, service)
}

fn json_of(out: &Output) -> Value {
    serde_json::from_str(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", out.stdout))
}

fn delegate(sb: &Sandbox, goal: &str) -> String {
    let out = sb.cli(&["delegate", "--goal", goal, "--difficulty", "simple"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    out.stdout.split_whitespace().next().unwrap().to_owned()
}

/// A task that ran to `done`.
fn done_task(sb: &Sandbox, goal: &str) -> String {
    let id = delegate(sb, goal);
    let waited = sb.cli(&["wait", &id, "--timeout", "60"]);
    assert_eq!(waited.code, 0, "{}", waited.stderr);
    assert!(waited.stdout.contains("  done  "), "{}", waited.stdout);
    id
}

fn summary(sb: &Sandbox, id: &str) -> Value {
    json_of(&sb.cli(&["tasks", id, "--json"]))
}

fn stored(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .ok()
        .and_then(|mut store| store.read(id).ok().flatten())
        .unwrap_or(Value::Null)
}

fn quiet(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(!log.exists(), "a service manager was reached");
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn review_accept_and_reject_print_the_confirmation_and_the_json() {
    let (sb, service) = running(&two_turns());
    let first = done_task(&sb, "write a note");
    let accepted = sb.cli(&["review", &first, "--accept", "--note", "looks fine"]);
    assert_eq!(accepted.code, 0, "{}", accepted.stderr);
    assert_eq!(accepted.stdout, format!("{first} reviewed\n"));
    let review = &stored(&sb, &first)["review"];
    assert_eq!(review["accepted"], true, "{review}");
    assert_eq!(review["note"], "looks fine", "{review}");
    assert_eq!(summary(&sb, &first)["review"]["accepted"], true);

    let second = done_task(&sb, "write another note");
    let rejected = sb.cli(&["review", &second, "--reject", "--kind", "debug", "--json"]);
    assert_eq!(rejected.code, 0, "{}", rejected.stderr);
    // One line of compact JSON, as `JSON.stringify` printed it.
    assert_eq!(rejected.stdout.trim_end().lines().count(), 1);
    let json = json_of(&rejected);
    assert_eq!(json["task"]["id"], second.as_str(), "{json}");
    assert_eq!(json["task"]["review"]["accepted"], false, "{json}");
    assert_eq!(stored(&sb, &second)["review"]["kind"], "debug");
    drop(service);
    quiet(&sb);
}

#[test]
fn review_send_back_continues_the_task_and_retry_on_starts_another() {
    let (sb, service) = running(&two_turns());
    let id = done_task(&sb, "write a note");
    let sent = sb.cli(&["review", &id, "--send-back", "--note", "fix the typo"]);
    assert_eq!(sent.code, 0, "{}", sent.stderr);
    assert_eq!(sent.stdout, format!("{id} reviewed\n"));
    assert!(
        sb.wait_until(WAIT, || {
            let t = stored(&sb, &id);
            t["attempts"].as_array().is_some_and(|a| a.len() == 2) && t["run"].is_null()
        }),
        "{}",
        stored(&sb, &id)
    );
    assert_eq!(stored(&sb, &id)["state"], "done");

    let other = done_task(&sb, "write a second note");
    let retried = sb.cli(&["review", &other, "--retry-on", "claude-code", "--json"]);
    assert_eq!(retried.code, 0, "{}", retried.stderr);
    let json = json_of(&retried);
    let new_id = json["retry"]["task_id"]
        .as_str()
        .or_else(|| json["retry"]["id"].as_str())
        .unwrap_or_else(|| panic!("{json}"))
        .to_owned();
    assert_ne!(new_id, other, "{json}");
    assert_eq!(sb.cli(&["stop", &new_id]).code, 0);
    drop(service);
    quiet(&sb);
}

#[test]
fn review_wants_exactly_one_verdict_and_names_what_is_wrong() {
    let (sb, service) = running(&two_turns());
    let id = done_task(&sb, "write a note");
    let message = "give exactly one of --accept, --reject, --send-back or --retry-on <executor>";
    for args in [
        vec!["review", id.as_str()],
        vec!["review", id.as_str(), "--accept", "--reject"],
        vec!["review", id.as_str(), "--send-back", "--retry-on", "codex"],
    ] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{}", out.stdout);
        assert!(out.stderr.contains(message), "{args:?}: {}", out.stderr);
    }
    // A missing executor is a usage error, a missing id too.
    assert_eq!(sb.cli(&["review", &id, "--retry-on"]).code, 2);
    let usage = sb.cli(&["review", "--accept"]);
    assert_eq!(usage.code, 2);
    assert!(
        usage.stderr.contains("usage: pacer review"),
        "{}",
        usage.stderr
    );
    let unknown = sb.cli(&["review", "t-none", "--accept"]);
    assert_eq!(unknown.code, 2, "{}", unknown.stderr);
    assert!(
        unknown.stderr.contains("unknown task t-none"),
        "{}",
        unknown.stderr
    );
    assert!(stored(&sb, &id)["review"].is_null());
    drop(service);
}

#[test]
fn request_review_records_the_note_and_checks_the_revision() {
    let (sb, service) = running(&two_turns());
    let id = done_task(&sb, "write a note");
    let out = sb.cli(&["task", "request-review", &id, "--note", "please look"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout, format!("{id} review requested\n"));
    assert_eq!(stored(&sb, &id)["reviewRequest"]["note"], "please look");
    let rev = stored(&sb, &id)["rev"].as_i64().unwrap().to_string();
    let json = sb.cli(&[
        "task",
        "request-review",
        &id,
        "--note",
        "again",
        "--expect-rev",
        &rev,
        "--json",
    ]);
    assert_eq!(json.code, 0, "{}", json.stderr);
    assert_eq!(json.stdout.trim_end().lines().count(), 1);
    assert_eq!(json_of(&json)["task"]["id"], id.as_str());
    // A stale revision, a missing note and an unknown task each fail with exit 2.
    let stale = sb.cli(&[
        "task",
        "request-review",
        &id,
        "--note",
        "x",
        "--expect-rev",
        "999",
    ]);
    assert_eq!(stale.code, 2, "{}", stale.stderr);
    let no_note = sb.cli(&["task", "request-review", &id]);
    assert_eq!(no_note.code, 2);
    assert!(no_note.stderr.contains("note"), "{}", no_note.stderr);
    let none = sb.cli(&["task", "request-review", "t-none", "--note", "x"]);
    assert_eq!(none.code, 2);
    assert!(
        none.stderr.contains("unknown task t-none"),
        "{}",
        none.stderr
    );
    let bad_rev = sb.cli(&[
        "task",
        "request-review",
        &id,
        "--note",
        "x",
        "--expect-rev",
        "0",
    ]);
    assert_eq!(bad_rev.code, 2);
    drop(service);
    quiet(&sb);
}

#[test]
fn dismiss_hides_settled_tasks_and_reports_unknown_ones() {
    let (sb, service) = running(&two_turns());
    let first = done_task(&sb, "write a note");
    let second = done_task(&sb, "write another note");
    let out = sb.cli(&["dismiss", &first, "t-none", &second]);
    assert_eq!(out.code, 2, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        format!("{first} dismissed\n{second} dismissed\n")
    );
    assert_eq!(out.stderr, "pacer: unknown task t-none\n");
    assert!(!stored(&sb, &first)["dismissed"].is_null());
    assert!(!stored(&sb, &second)["dismissed"].is_null());
    // A dismissed task stays in the list, as it did in the TypeScript CLI.
    let all = sb.cli(&["tasks", "--all"]);
    assert!(all.stdout.contains(&first), "{}", all.stdout);
    // All known is exit 0; `--json` prints the same lines as the TypeScript CLI.
    let third = done_task(&sb, "a third note");
    let json = sb.cli(&["dismiss", &third, "--json"]);
    assert_eq!(json.code, 0, "{}", json.stderr);
    assert_eq!(json.stdout, format!("{third} dismissed\n"));
    let only_unknown = sb.cli(&["dismiss", "t-none"]);
    assert_eq!(only_unknown.code, 2);
    assert!(only_unknown.stdout.is_empty(), "{}", only_unknown.stdout);
    let usage = sb.cli(&["dismiss"]);
    assert_eq!(usage.code, 2);
    assert!(
        usage.stderr.contains("usage: pacer dismiss"),
        "{}",
        usage.stderr
    );
    drop(service);
    quiet(&sb);
}

#[test]
fn answer_resumes_a_waiting_task_and_refuses_a_settled_one() {
    let (sb, service) = running(&asking());
    let id = delegate(&sb, "pick a database");
    assert!(
        sb.wait_until(WAIT, || {
            let q = &stored(&sb, &id)["question"];
            q.is_object() && q["answer"].is_null()
        }),
        "{}",
        stored(&sb, &id)
    );
    // Flags before `--`, the answer after it, so a dash-led answer is text.
    let out = sb.cli(&["answer", "--json", &id, "--", "SQLite"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let json = json_of(&out);
    assert_eq!(json["task"]["task_id"], id.as_str(), "{json}");
    // With `--json` the answer is indented by two spaces.
    assert!(out.stdout.starts_with("{\n  \""), "{}", out.stdout);
    let waited = sb.cli(&["wait", &id, "--timeout", "60"]);
    assert_eq!(waited.code, 0, "{}", waited.stderr);
    assert!(waited.stdout.contains("  done  "), "{}", waited.stdout);
    let late = sb.cli(&["answer", &id, "again"]);
    assert_eq!(late.code, 2, "{}", late.stderr);
    assert!(late.stdout.is_empty(), "{}", late.stdout);
    assert!(late.stderr.starts_with("pacer: "), "{}", late.stderr);
    drop(service);
    quiet(&sb);
}

#[test]
fn answer_prints_compact_json_without_the_flag_and_checks_its_arguments() {
    let (sb, service) = running(&asking());
    let id = delegate(&sb, "pick a database");
    assert!(sb.wait_until(WAIT, || {
        let q = &stored(&sb, &id)["question"];
        q.is_object() && q["answer"].is_null()
    }));
    let out = sb.cli(&["answer", &id, "--", "-- not a flag"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout.trim_end().lines().count(), 1, "{}", out.stdout);
    assert_eq!(json_of(&out)["task"]["task_id"], id.as_str());
    // A question id goes to the question operations; an unknown one is refused.
    let question = sb.cli(&[
        "answer",
        "q_abcdefghij",
        "yes",
        "--note",
        "n",
        "--expect-rev",
        "2",
    ]);
    assert_eq!(question.code, 2, "{}", question.stderr);
    assert!(
        question.stderr.contains("unknown question q_abcdefghij"),
        "{}",
        question.stderr
    );
    // A single dash is a flag to the table parser: the text of an answer goes after `--`.
    let dash = sb.cli(&["answer", "t-1", "-x"]);
    assert_eq!(dash.code, 2);
    assert!(dash.stderr.contains("unknown flag -x"), "{}", dash.stderr);
    for args in [
        vec!["answer", "t-1"],
        vec!["answer"],
        vec!["answer", "t-1", "a", "b"],
    ] {
        let usage = sb.cli(&args);
        assert_eq!(usage.code, 2, "{args:?}");
        assert!(
            usage.stderr.contains("usage: pacer answer"),
            "{}",
            usage.stderr
        );
    }
    let bad_rev = sb.cli(&["answer", "q_abcdefghij", "yes", "--expect-rev", "x"]);
    assert_eq!(bad_rev.code, 2);
    drop(service);
}

#[test]
fn send_reaches_the_service_and_refuses_what_has_no_live_terminal() {
    let (sb, service) = running(&two_turns());
    let id = done_task(&sb, "write a note");
    let out = sb.cli(&["send", &id, "hello"]);
    assert_eq!(out.code, 2, "{}", out.stderr);
    assert!(out.stdout.is_empty(), "{}", out.stdout);
    assert_eq!(out.stderr, "pacer: task is done, not running\n");
    let forced = sb.cli(&["send", &id, "hello", "--force", "--json"]);
    assert_eq!(forced.code, 2, "{}", forced.stderr);
    let none = sb.cli(&["send", "t-none", "hello"]);
    assert_eq!(none.code, 2);
    assert!(
        none.stderr.contains("unknown task t-none"),
        "{}",
        none.stderr
    );
    for args in [vec!["send", "t-1"], vec!["send"]] {
        let usage = sb.cli(&args);
        assert_eq!(usage.code, 2, "{args:?}");
        assert!(
            usage.stderr.contains("usage: pacer send"),
            "{}",
            usage.stderr
        );
    }
    drop(service);
    quiet(&sb);
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// A reviewed task settled 20 days ago, as the TypeScript store wrote it.
fn seed_old_task(path: &Path, id: &str, repo: &Path) {
    let settled = now() - 20.0 * 86_400.0;
    let task = json!({
        "id": id, "rev": 2, "state": "done", "createdAt": settled - 60.0,
        "settledAt": settled, "brief": {"repo": repo, "goal": "an old goal"},
        "attempts": [{"startedAt": settled - 60.0, "endedAt": settled, "executor": "claude-code"}],
        "executor": "claude-code", "review": {"at": settled + 60.0, "accepted": true},
    });
    fs::create_dir_all(path).unwrap();
    fs::write(
        path.join(format!("{id}.json")),
        serde_json::to_vec_pretty(&task).unwrap(),
    )
    .unwrap();
}

#[test]
fn prune_dry_run_then_prune_then_restore_with_text_and_json() {
    let mut sb = home();
    // No service: `prune` and `restore` run in process.
    sb.set_env("PACER_API", "inprocess");
    let id = "t-20261128-100000-00a5";
    seed_old_task(&sb.pacer_home().join("tasks"), id, &sb.repo());
    let dry = sb.cli(&["tasks", "prune", "--dry-run"]);
    assert_eq!(dry.code, 0, "{}", dry.stderr);
    let lines: Vec<&str> = dry.stdout.lines().collect();
    assert!(lines[0].starts_with(&format!("{id} -> ")), "{}", dry.stdout);
    assert!(
        lines.last().unwrap().starts_with("would archive 1 tasks; "),
        "{}",
        dry.stdout
    );
    assert_eq!(summary(&sb, id)["state"], "done");
    assert_ne!(
        stored(&sb, id)["archived"],
        json!(true),
        "a dry run archived the task"
    );
    let dry_json = sb.cli(&["tasks", "prune", "--dry-run", "--json"]);
    assert_eq!(dry_json.code, 0, "{}", dry_json.stderr);
    let keys: Vec<String> = json_of(&dry_json)
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(keys, ["dryRun", "tasks", "bytesSaved", "workingSetBytes"]);
    // Indented by one space, as `JSON.stringify(result, null, 1)`.
    assert!(
        dry_json.stdout.starts_with("{\n \"dryRun\": true,"),
        "{}",
        dry_json.stdout
    );
    let pruned = sb.cli(&["tasks", "prune"]);
    assert_eq!(pruned.code, 0, "{}", pruned.stderr);
    assert!(
        pruned
            .stdout
            .lines()
            .last()
            .unwrap()
            .starts_with("archived 1 tasks; "),
        "{}",
        pruned.stdout
    );
    assert_eq!(stored(&sb, id)["archived"], true);
    let again = sb.cli(&["tasks", "prune"]);
    assert!(
        again
            .stdout
            .starts_with("archived 0 tasks; 0 bytes saved; 0 bytes removed from working set"),
        "{}",
        again.stdout
    );
    let restored = sb.cli(&["tasks", "restore", id]);
    assert_eq!(restored.code, 0, "{}", restored.stderr);
    assert_eq!(restored.stdout, format!("restored {id}\n"));
    assert_ne!(stored(&sb, id)["archived"], json!(true));
    // `--json` prints the restored task, indented by one space.
    let pruned = sb.cli(&["tasks", "prune"]);
    assert_eq!(pruned.code, 0, "{}", pruned.stderr);
    let json = sb.cli(&["tasks", "restore", id, "--json"]);
    assert_eq!(json.code, 0, "{}", json.stderr);
    assert!(
        json.stdout.starts_with("{\n \"task_id\": "),
        "{}",
        json.stdout
    );
    assert_eq!(json_of(&json)["task_id"], id);
    let none = sb.cli(&["tasks", "restore", "t-none"]);
    assert_eq!(none.code, 2);
    assert!(
        none.stderr.contains("unknown task t-none"),
        "{}",
        none.stderr
    );
    for args in [vec!["tasks", "restore"], vec!["tasks", "prune", "extra"]] {
        let usage = sb.cli(&args);
        assert_eq!(usage.code, 2, "{args:?}");
        assert!(
            usage.stderr.contains("usage: pacer tasks"),
            "{}",
            usage.stderr
        );
    }
    quiet(&sb);
}

#[test]
fn prune_and_restore_reach_a_running_service_too() {
    let (sb, service) = running(&two_turns());
    let id = done_task(&sb, "write a note");
    let out = sb.cli(&["tasks", "prune", "--dry-run"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "would archive 0 tasks; 0 bytes saved; 0 bytes removed from working set\n"
    );
    // A task that is not archived restores to itself.
    let restored = sb.cli(&["tasks", "restore", &id]);
    assert_eq!(restored.code, 0, "{}", restored.stderr);
    drop(service);
    quiet(&sb);
}

#[test]
fn with_no_service_the_verbs_that_need_it_say_so() {
    let (mut sb, service) = running(&two_turns());
    let id = done_task(&sb, "write a note");
    let other = done_task(&sb, "write another note");
    drop(service);
    sb.unset_env("PACER_PORT");
    sb.set_env("PACER_API", "inprocess");
    // A review is carried out in process, as the TypeScript CLI did.
    let reviewed = sb.cli(&["review", &other, "--accept"]);
    assert_eq!(reviewed.code, 0, "{}", reviewed.stderr);
    assert_eq!(reviewed.stdout, format!("{other} reviewed\n"));
    assert!(!stored(&sb, &other)["review"].is_null());
    let out = sb.cli(&["answer", &id, "yes"]);
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(out.stdout.is_empty(), "{}", out.stdout);
    assert!(out.stderr.contains("service_not_running"), "{}", out.stderr);
    assert!(stored(&sb, &id)["review"].is_null());
    // The operations the store answers by itself work without one.
    let req = sb.cli(&["task", "request-review", &id, "--note", "n"]);
    assert_eq!(req.code, 0, "{}", req.stderr);
    let dismissed = sb.cli(&["dismiss", &id]);
    assert_eq!(
        dismissed.stdout,
        format!("{id} dismissed\n"),
        "{}",
        dismissed.stderr
    );
    // A selected port nobody listens on is the client's failure, not a hang.
    let mut dead = home();
    dead.set_env("PACER_PORT", "9");
    let out = dead.cli(&["review", "t-1", "--accept"]);
    assert_eq!(out.code, 2, "{}", out.stderr);
    assert!(
        out.stderr.contains("The selected service is unavailable"),
        "{}",
        out.stderr
    );
    quiet(&sb);
}

#[test]
fn executors_and_orchestrators_get_the_refusals_the_typescript_cli_gave() {
    let (mut sb, service) = running(&two_turns());
    let id = done_task(&sb, "write a note");
    sb.set_env("PACER_ROLE", "executor");
    // No work grant: an executor may not review, delegate onward, answer or send.
    let review = sb.cli(&["review", &id, "--accept"]);
    assert_eq!(review.code, 2, "{}", review.stderr);
    assert!(
        review
            .stderr
            .contains("executors cannot review their own task"),
        "{}",
        review.stderr
    );
    for args in [
        vec!["review", id.as_str(), "--send-back"],
        vec!["review", id.as_str(), "--retry-on", "codex"],
        vec!["answer", id.as_str(), "yes"],
        vec!["send", id.as_str(), "hi"],
    ] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{}", out.stdout);
        assert!(
            out.stderr
                .contains("pacer executors cannot delegate onward")
                || out.stderr.contains("executors cannot use pacer send"),
            "{args:?}: {}",
            out.stderr
        );
    }
    for args in [
        vec!["dismiss", id.as_str()],
        vec!["tasks", "prune"],
        vec!["tasks", "restore", id.as_str()],
        vec!["task", "request-review", id.as_str(), "--note", "x"],
    ] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(
            out.stderr
                .contains("Executor client requires a scoped work grant"),
            "{args:?}: {}",
            out.stderr
        );
    }
    // An orchestrator turn never retries on another executor, and has no other person verb.
    sb.set_env("PACER_ROLE", "orchestrator");
    let retry_on = sb.cli(&["review", &id, "--retry-on", "codex"]);
    assert_eq!(retry_on.code, 2, "{}", retry_on.stderr);
    assert!(
        retry_on
            .stderr
            .contains("orchestrator cannot delegate via --retry-on"),
        "{}",
        retry_on.stderr
    );
    for args in [
        vec!["dismiss", id.as_str()],
        vec!["send", id.as_str(), "hi"],
        vec!["tasks", "prune"],
        vec!["tasks", "restore", id.as_str()],
        vec!["task", "request-review", id.as_str(), "--note", "x"],
    ] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(
            out.stderr.contains("orchestrator role only allows"),
            "{args:?}: {}",
            out.stderr
        );
    }
    // Without its run grant the orchestrator cannot reach the service at all.
    let no_grant = sb.cli(&["review", &id, "--accept"]);
    assert_eq!(no_grant.code, 2, "{}", no_grant.stderr);
    assert!(
        no_grant.stderr.contains("requires a live PACER_RUN_GRANT"),
        "{}",
        no_grant.stderr
    );
    // A work grant runs `review` only (and it is the grant that is sent, not the person).
    sb.unset_env("PACER_ROLE");
    sb.set_env("PACER_WORK_GRANT", "pwg_x");
    for args in [
        vec!["dismiss", id.as_str()],
        vec!["answer", id.as_str(), "x"],
        vec!["send", id.as_str(), "x"],
        vec!["tasks", "prune"],
    ] {
        let out = sb.cli(&args);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(
            out.stderr
                .contains("work grants only allow scoped dispatch commands"),
            "{args:?}: {}",
            out.stderr
        );
    }
    let granted = sb.cli(&["review", &id, "--accept"]);
    assert_eq!(granted.code, 2, "{}", granted.stderr);
    assert!(
        !granted.stderr.contains("work grants only allow"),
        "{}",
        granted.stderr
    );
    drop(service);
}

/// Replaces the byte counts of a prune summary and drops the task files it lists: the Rust store
/// keeps no `<id>.json` of its own, so only the TypeScript output lists one.
fn prune_shape(text: &str) -> String {
    text.lines()
        .filter(|line| !line.starts_with("  $PACER_HOME/tasks/"))
        .map(|line| {
            let Some((head, _)) = line.split_once(" tasks; ") else {
                return line.to_owned();
            };
            format!("{head} tasks; N bytes saved; N bytes removed from working set")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text, the error text and the exit code the TypeScript CLI printed for the same commands on
/// the same tasks (`test/fixtures/cli-review`).
#[test]
fn text_and_exit_codes_match_the_typescript_cli() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/cli-review/ts-output.json"
    ))
    .unwrap();
    let mut main = home();
    let mut prune = home();
    let mut prune_json = home();
    let seed = |sb: &Sandbox, key: &str| {
        let dir = sb.pacer_home().join("tasks");
        fs::create_dir_all(&dir).unwrap();
        for task in oracle["seed"][key].as_array().unwrap() {
            let text = task
                .to_string()
                .replace("$REPO", sb.repo().to_str().unwrap());
            fs::write(
                dir.join(format!("{}.json", task["id"].as_str().unwrap())),
                text,
            )
            .unwrap();
        }
    };
    seed(&main, "main");
    seed(&prune, "prune");
    seed(&prune_json, "prune_json");
    // `main` runs against a service (review, answer and send are its work); `prune` in process.
    claude(&main, &two_turns());
    let service = main.serve();
    main.set_env("PACER_PORT", &service.port.to_string());
    prune.set_env("PACER_API", "inprocess");
    prune_json.set_env("PACER_API", "inprocess");
    for case in oracle["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        if name == "review retry-on without executor" {
            continue;
        }
        let sb = match case["home"].as_str().unwrap() {
            "main" => &main,
            "prune" => &prune,
            _ => &prune_json,
        };
        let args: Vec<&str> = case["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        let out = sb.cli(&args);
        let fix = |text: &str| {
            let text = text.replace(sb.pacer_home().to_str().unwrap(), "$PACER_HOME");
            if name.starts_with("prune") {
                prune_shape(&text)
            } else {
                text
            }
        };
        if case["shape"] == true {
            // Times and repository keys differ run to run: the keys, in order, and their types.
            assert_eq!(out.code, 0, "{name}: {}", out.stderr);
            let want: Value = serde_json::from_str(case["stdout"].as_str().unwrap()).unwrap();
            assert_eq!(shape(&json_of(&out)), shape(&want), "{name}");
            continue;
        }
        let (stdout, stderr) = (fix(&out.stdout), fix(&out.stderr));
        let (want_out, want_err) = (
            fix_expected(case["stdout"].as_str().unwrap(), name),
            fix_expected(case["stderr"].as_str().unwrap(), name),
        );
        assert_eq!(
            out.code,
            case["code"].as_i64().unwrap() as i32,
            "{name}: {stderr}"
        );
        assert_eq!(stdout.trim_end(), want_out.trim_end(), "{name} stdout");
        assert_eq!(stderr.trim_end(), want_err.trim_end(), "{name} stderr");
    }
    drop(service);
}

fn fix_expected(text: &str, name: &str) -> String {
    if name.starts_with("prune") {
        prune_shape(text)
    } else {
        text.to_owned()
    }
}

/// The keys of a JSON value in order with the type of each value; arrays are not looked into
/// (the Rust attempt rows carry the keys of `task.get`, the stored ones what was written).
fn shape(value: &Value) -> String {
    match value {
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{k}:{}", shape(v)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Array(_) => "array".into(),
        Value::Null => "null".into(),
        Value::Bool(_) => "bool".into(),
        Value::Number(_) => "number".into(),
        Value::String(_) => "string".into(),
    }
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

/// A run waiting on a human step, and a live run grant for it (`mcp_grants`/`run_grant` fixture).
fn granted_run(sb: &Sandbox, service: &Service, decision: &str) -> (String, String) {
    let id = format!("grant-{decision}");
    let source = format!(
        "id: {id}\nversion: 1\nentry: q\nsteps:\n  q:\n    type: human\n    decision: {decision}\n    question:\n      text: Continue?\n      kind: yes_no\n  done:\n    type: end\nedges:\n  - [q, done]\n"
    );
    ok(sb, service, "workflow.add", json!({"source": source}));
    let run = ok(
        sb,
        service,
        "run.start",
        json!({"workflow": id, "repo": sb.repo(), "brief": "wait"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let token = format!("prg_{:0>64}", hex::encode(decision));
    db.execute("INSERT INTO workflow_turns(id, run_id, planner, status, started_at, deadline) VALUES (?, ?, 'claude-code', 'running', 1, 9.0e15)", rusqlite::params![format!("cli-turn-{decision}"), run]).unwrap();
    db.execute(
        "INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES (?,?,0,9.0e15,'run',?)",
        rusqlite::params![
            hex::encode(sha2::Sha256::digest(token.as_bytes())),
            format!("cli-turn-{decision}"),
            run
        ],
    )
    .unwrap();
    (run, token)
}

fn as_orchestrator(sb: &mut Sandbox, service: &Service, token: &str) {
    sb.set_env("PACER_PORT", &service.port.to_string());
    sb.set_env("PACER_ROLE", "orchestrator");
    sb.set_env("PACER_RUN_GRANT", token);
}

#[test]
fn an_orchestrator_with_a_run_grant_reviews_its_own_run_and_nothing_else() {
    let mut sb = home();
    let service = sb.serve();
    let (own, token) = granted_run(&sb, &service, "must");
    let (foreign, _) = granted_run(&sb, &service, "auto");
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let ids = ["t-20261211-000000-aabb", "t-20261211-000001-aacc"];
    for (run, id) in [(&own, ids[0]), (&foreign, ids[1])] {
        store.insert(&json!({"id": id, "rev": 1, "state": "done", "kind": "debug", "brief": {"repo": sb.repo(), "goal": "review"}, "createdAt": 1, "attempts": [], "result": {"status": "done", "report": "ok", "files": ""}}), 1.0).unwrap();
        db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at,advanced_at) VALUES (?,'review',1,'',?,'done',1,1)", rusqlite::params![run, id]).unwrap();
    }
    as_orchestrator(&mut sb, &service, &token);
    // Not the own run's task: the service refuses, whatever the CLI would have sent.
    let refused = sb.cli(&["review", ids[1], "--accept"]);
    assert_eq!(refused.code, 2, "{}", refused.stdout);
    assert_eq!(
        refused.stderr,
        "pacer: Operation is outside this run grant\n"
    );
    assert!(stored(&sb, ids[1])["review"].is_null());
    // The own run's task: reviewed, with no `expect_rev` sent (the grant cannot read the rev).
    let accepted = sb.cli(&["review", ids[0], "--accept", "--note", "by the grant"]);
    assert_eq!(accepted.code, 0, "{}", accepted.stderr);
    assert_eq!(accepted.stdout, format!("{} reviewed\n", ids[0]));
    let review = &stored(&sb, ids[0])["review"];
    assert_eq!(review["accepted"], true, "{review}");
    assert_eq!(review["note"], "by the grant", "{review}");
    quiet(&sb);
}

#[test]
fn an_orchestrator_with_a_run_grant_answers_its_own_runs_question() {
    let mut sb = home();
    let service = sb.serve();
    let (run, token) = granted_run(&sb, &service, "auto");
    let current = ok(&sb, &service, "run.get", json!({"id": run}));
    ok(
        &sb,
        &service,
        "run.set_auto",
        json!({"id": run, "expect_rev": current["run"]["rev"], "auto": true}),
    );
    let question = ok(&sb, &service, "question.list", json!({"run": run}))[0].clone();
    let qid = question["id"].as_str().unwrap().to_owned();
    as_orchestrator(&mut sb, &service, &token);
    let answered = sb.cli(&["answer", &qid, "yes"]);
    assert_eq!(answered.code, 0, "{}", answered.stderr);
    // The answer is the question as the service holds it now, on one line.
    assert_eq!(answered.stdout.trim_end().lines().count(), 1);
    let printed = json_of(&answered);
    assert_eq!(printed["status"], "answered", "{printed}");
    assert_eq!(printed["answer"], "yes", "{printed}");
    assert_eq!(printed["answeredBy"], "orchestrator", "{printed}");
    let held = ok(&sb, &service, "question.get", json!({"id": qid}));
    assert_eq!(held["status"], "answered", "{held}");
    quiet(&sb);
}

/// Accepting a task a diagnostics check started reruns the check, as TypeScript did, and records
/// the outcome on the task and in the activity feed.
#[test]
fn accepting_a_doctor_fix_task_rechecks_its_diagnostic() {
    let (sb, service) = running(&two_turns());
    let mark = |id: &str, check: &str| {
        pacer_store::TaskStore::open(sb.pacer_home())
            .unwrap()
            .update_current(id, 1_800_000_000.0, |task| {
                task["diagnosticCheck"] = check.into();
                Ok(())
            })
            .unwrap();
    };
    let wait_recheck = |id: &str| -> Value {
        let until = std::time::Instant::now() + WAIT;
        loop {
            let recheck = stored(&sb, id)["diagnosticRecheck"].clone();
            if !recheck.is_null() || std::time::Instant::now() > until {
                return recheck;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    let activity =
        || fs::read_to_string(sb.pacer_home().join("state/activity.jsonl")).unwrap_or_default();
    // A check the rerun still reports healthy: fixed.
    let fixed = done_task(&sb, "fix the strategy check");
    mark(&fixed, "Strategy");
    let out = sb.cli(&["review", &fixed, "--accept"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let recheck = wait_recheck(&fixed);
    assert_eq!(recheck["passed"], true, "{recheck}");
    assert!(recheck["at"].is_number() && recheck["detail"].is_string());
    assert!(
        activity().contains("Fixed and rechecked · Strategy"),
        "{}",
        activity()
    );
    // A check the rerun does not report at all did not pass.
    let broken = done_task(&sb, "fix a check that never runs");
    mark(&broken, "Imaginary check");
    let out = sb.cli(&["review", &broken, "--accept"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let recheck = wait_recheck(&broken);
    assert_eq!(recheck["passed"], false, "{recheck}");
    assert_eq!(recheck["level"], Value::Null, "{recheck}");
    assert!(
        activity().contains("Still failing after fix · Imaginary check: The check did not run."),
        "{}",
        activity()
    );
    // An accepted review of a task no check started rechecks nothing.
    let plain = done_task(&sb, "an ordinary task");
    let out = sb.cli(&["review", &plain, "--accept"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    std::thread::sleep(Duration::from_secs(2));
    assert!(stored(&sb, &plain)["diagnosticRecheck"].is_null());
    drop(service);
}
