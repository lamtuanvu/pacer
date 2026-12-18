#![allow(clippy::unwrap_used)]
//! S1.13 scenarios K3-K5, S6 and the notify part of V6: the pump publishes what the outbox and
//! `/v3/events` serve, with the core off. Tasks are seeded into `tasks.db` the way the runner
//! will write them; the notifier is never a real one (a presenter client is registered where a
//! delivery is wanted, otherwise the service has none).
use pacer_acceptance::{Opts, Recipe, Sandbox, Service, SseEvent, SseReader};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{fs, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\nexecution:\n  idle_after_min: 1\n  no_progress_min: 2\n";

fn off() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    sb.stub("launchctl", Recipe::Broken);
    sb.stub("systemctl", Recipe::Broken);
    sb.stub("codex", Recipe::Ok);
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), STRATEGY).unwrap();
    sb
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

const A: &str = "t-20261210-100000-aaaa";
const B: &str = "t-20261210-100001-bbbb";

fn task(sb: &Sandbox, id: &str, state: &str, created: f64) -> Value {
    json!({"id":id,"rev":1,"state":state,"createdAt":created,"title":format!("Task {id}"),
        "brief":{"repo":sb.repo(),"goal":"Fix the thing"},"attempts":[],"executor":"codex"})
}

fn seed(sb: &Sandbox, task: &Value) {
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    store.insert(task, now()).unwrap();
}

fn update(sb: &Sandbox, id: &str, f: impl FnOnce(&mut Value)) {
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    let rev = store.read(id).unwrap().unwrap()["rev"].as_i64().unwrap();
    store.update(id, rev, now(), f).unwrap();
}

/// A live presenter: a desktop client with a fresh heartbeat.
fn presenter(sb: &Sandbox) {
    let state = sb.pacer_home().join("state");
    fs::create_dir_all(&state).unwrap();
    let row = json!([{"client_id":"desk-1","kind":"desktop","version":"1","notifier":true,
        "registeredAt":now(),"heartbeatAt":now()}]);
    fs::write(state.join("clients.json"), row.to_string()).unwrap();
}

/// Reads events until `found` is satisfied or `timeout` passes. Returns everything read.
fn read_until(
    stream: &mut SseReader,
    timeout: Duration,
    mut found: impl FnMut(&[SseEvent]) -> bool,
) -> Vec<SseEvent> {
    let end = std::time::Instant::now() + timeout;
    let mut all = Vec::new();
    while std::time::Instant::now() < end {
        if let Some(event) = stream.next_event(Duration::from_millis(500)) {
            all.push(event);
            if found(&all) {
                break;
            }
        }
    }
    all
}

fn data(event: &SseEvent) -> Value {
    serde_json::from_str(&event.data).unwrap_or(Value::Null)
}

#[cfg(feature = "test-seams")]
fn outbox_seqs(sb: &Sandbox) -> Vec<u64> {
    fs::read_to_string(sb.pacer_home().join("link/outbox.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|e| e["seq"].as_u64().unwrap())
        .collect()
}

#[cfg(feature = "test-seams")]
fn assert_contiguous(seqs: &[u64]) {
    assert!(!seqs.is_empty());
    for pair in seqs.windows(2) {
        assert_eq!(pair[1], pair[0] + 1, "gap or duplicate in {seqs:?}");
    }
}

/// K3: a `since` older than retention gets `reset` first, then events with v3 sequence numbers.
#[test]
fn k3_since_older_than_retention_resets_first_then_v3_seq() {
    let sb = off();
    let ctx = pacer_foundation::Ctx::with(sb.home(), sb.pacer_home(), Default::default(), now());
    let entries: Vec<Value> = (1..=1251)
        .map(|seq| json!({"seq":seq,"at":now(),"envelope":{"type":"config","data":{"area":"config","at":now()}}}))
        .collect();
    pacer_store::append_outbox(&ctx, &entries).unwrap();
    let service = sb.serve();
    let mut stream = sb.events(&service, Some("1"));
    assert_eq!(stream.status, 200);
    let events = read_until(&mut stream, Duration::from_secs(20), |e| e.len() >= 2);
    assert_eq!(events[0].event, "reset", "{events:?}");
    let reset: u64 = events[0].id.parse().unwrap();
    let next: u64 = events[1].id.parse().unwrap();
    assert!(reset >= 3_000_000_000_000 && next > reset, "{events:?}");
}

fn wait_for_pump(sb: &Sandbox, service: &Service) {
    assert!(
        sb.wait_until(Duration::from_secs(20), || {
            sb.http_raw(service, "GET", "/health").json()["runtime"]["loops"]["pump"]["ticks"]
                .as_u64()
                .unwrap_or(0)
                > 0
        }),
        "the pump never ticked"
    );
}

/// K4: a failed task raises the `task-<id>` alert on SSE (as `notify`), an activity line, and a
/// delivered notification in `notified.json`.
#[test]
fn k4_a_failed_task_alerts_on_sse_with_an_activity_line_and_a_ledger_entry() {
    let sb = off();
    presenter(&sb);
    fs::write(
        sb.pacer_home().join("settings.json"),
        r#"{"notifications":"all"}"#,
    )
    .unwrap();
    seed(&sb, &task(&sb, A, "running", now() - 100.0));
    let service = sb.serve();
    wait_for_pump(&sb, &service);
    let mut stream = sb.events(&service, Some("0"));
    update(&sb, A, |t| t["state"] = json!("failed"));
    let key = format!("task-{A}");
    let events = read_until(&mut stream, Duration::from_secs(30), |events| {
        events.iter().any(|e| {
            e.event == "notify" && data(e)["key"].as_str().is_some_and(|k| k.starts_with(&key))
        })
    });
    let alert = events
        .iter()
        .find(|e| {
            e.event == "notify" && data(e)["key"].as_str().is_some_and(|k| k.starts_with(&key))
        })
        .unwrap_or_else(|| panic!("no alert on SSE: {events:?}"));
    assert_eq!(data(alert)["title"], "Task failed on Codex");
    let log = fs::read_to_string(sb.pacer_home().join("state/activity.jsonl")).unwrap();
    assert!(
        log.contains("failed “Task t-20261210-100000-aaaa”"),
        "{log}"
    );
    assert!(
        sb.wait_until(Duration::from_secs(20), || {
            fs::read_to_string(sb.pacer_home().join("state/notified.json"))
                .map(|t| t.contains(&format!("failed:{A}")))
                .unwrap_or(false)
        }),
        "notified.json: {:?}",
        fs::read_to_string(sb.pacer_home().join("state/notified.json"))
    );
}

/// S6: an expired pause publishes `pause {removed:true}` and the file is gone.
#[test]
fn s6_an_expired_pause_publishes_removed_and_deletes_the_file() {
    let sb = off();
    let state = sb.pacer_home().join("state");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join("pause.json"),
        json!({"until": now() + 3.0, "reason": null, "by": null}).to_string(),
    )
    .unwrap();
    let service = sb.serve();
    let mut stream = sb.events(&service, Some("0"));
    let events = read_until(&mut stream, Duration::from_secs(30), |events| {
        events
            .iter()
            .any(|e| e.event == "pause" && data(e)["removed"] == true)
    });
    assert!(
        events
            .iter()
            .any(|e| e.event == "pause" && data(e)["removed"] == true),
        "{events:?}"
    );
    assert!(!state.join("pause.json").exists());
}

/// V6, notify part: a running task with no progress past `no_progress_min` is stalled (its task
/// event says so and a notification is delivered); a task waiting on a question is not.
#[test]
fn v6_a_silent_task_is_stalled_and_notified_but_one_waiting_on_a_question_is_not() {
    let sb = off();
    presenter(&sb);
    let mut silent = task(&sb, A, "running", now() - 900.0);
    silent["attemptStartedAt"] = json!(now() - 600.0);
    silent["progress"] =
        json!({"phase":"idle","lastOutputAt":now() - 600.0,"files":0,"commits":0,"logBytes":5});
    let mut asking = task(&sb, B, "running", now() - 900.0);
    asking["attemptStartedAt"] = json!(now() - 600.0);
    asking["question"] = json!({"text":"which one?","at": now() - 590.0});
    seed(&sb, &silent);
    seed(&sb, &asking);
    let service = sb.serve();
    let mut stream = sb.events(&service, Some("0"));
    let stalled_key = format!("stalled:{A}");
    let events = read_until(&mut stream, Duration::from_secs(40), |events| {
        let task = events.iter().any(|e| {
            e.event == "task" && data(e)["id"] == A && data(e)["progress"]["phase"] == "stalled"
        });
        let notify = events.iter().any(|e| {
            e.event == "notify"
                && data(e)["key"]
                    .as_str()
                    .is_some_and(|k| k.starts_with(&stalled_key))
        });
        task && notify
    });
    let phase = |id: &str| {
        events
            .iter()
            .rev()
            .find(|e| e.event == "task" && data(e)["id"] == id)
            .map(|e| data(e)["progress"]["phase"].clone())
    };
    assert_eq!(phase(A), Some(json!("stalled")), "{events:?}");
    assert_ne!(phase(B), Some(json!("stalled")), "{events:?}");
    assert!(
        events.iter().any(|e| e.event == "notify"
            && data(e)["key"]
                .as_str()
                .is_some_and(|k| k.starts_with(&stalled_key))),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|e| e.event == "notify"
            && data(e)["key"]
                .as_str()
                .is_some_and(|k| k.contains(&format!("stalled:{B}")))),
        "{events:?}"
    );
}

#[cfg(feature = "test-seams")]
mod seams {
    use super::*;

    fn dead(service: &mut Service, sb: &Sandbox) -> bool {
        sb.wait_until(Duration::from_secs(30), || {
            service.child_mut().try_wait().ok().flatten().is_some()
        })
    }

    /// The dead service may hold the shared `link` lock (stale only after 120 s, as in
    /// TypeScript); age it instead of waiting.
    fn age_link_lock(sb: &Sandbox) {
        let Ok(lock) = fs::OpenOptions::new()
            .write(true)
            .open(sb.pacer_home().join("orca/link.lock"))
        else {
            return;
        };
        lock.set_modified(std::time::SystemTime::now() - Duration::from_secs(600))
            .unwrap();
    }

    fn repaired(sb: &Sandbox, service: &Service) {
        let home = sb.pacer_home();
        assert!(
            sb.wait_until(Duration::from_secs(30), || {
                !home.join("link/pump-publish.json").exists() && outbox_seqs(sb).len() >= 3
            }),
            "journal not repaired: {:?} {:?} {:?}",
            outbox_seqs(sb),
            fs::read_dir(home.join("link"))
                .map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>()),
            sb.http_raw(service, "GET", "/health").json()["runtime"]["loops"]["pump"].to_string()
        );
        assert_contiguous(&outbox_seqs(sb));
        assert!(!home.join("link/pump-publish-0.jsonl").exists());
        assert!(!home.join("link/pump-publish-1.jsonl").exists());
        let latest: Value =
            serde_json::from_slice(&fs::read(home.join("link/latest.json")).unwrap()).unwrap();
        assert_eq!(latest["seq"].as_u64(), outbox_seqs(sb).last().copied());
    }

    /// K5: the service dies after the lines were appended and before the checkpoint.
    #[test]
    fn k5_killed_after_the_append_leaves_no_gap_or_duplicate_and_the_journal_repairs() {
        let mut sb = off();
        sb.set_env("PACER_TEST_SEAM_PUMP", "after_append");
        seed(&sb, &task(&sb, A, "running", now() - 100.0));
        let mut first = sb.serve();
        assert!(dead(&mut first, &sb), "the seam did not fire");
        assert!(sb.pacer_home().join("link/pump-publish.json").exists());
        let before = outbox_seqs(&sb);
        assert_contiguous(&before);
        let second = sb.serve();
        repaired(&sb, &second);
        // Nothing the dead service appended was appended a second time.
        let after = outbox_seqs(&sb);
        assert_eq!(&after[..before.len()], &before[..]);
    }

    /// K5: the service dies after the lines were appended but before `latest.json` was
    /// written. Recovery repairs `latest`, writes the ledger rows and leaves one task line.
    #[test]
    fn k5_killed_between_the_append_and_latest_repairs_without_a_second_task_line() {
        let mut sb = off();
        sb.set_env("PACER_TEST_SEAM_PUMP", "before_latest");
        seed(&sb, &task(&sb, A, "running", now() - 100.0));
        let mut first = sb.serve();
        assert!(dead(&mut first, &sb), "the seam did not fire");
        let home = sb.pacer_home();
        assert!(home.join("link/pump-publish.json").exists());
        let lines = |sb: &Sandbox| {
            fs::read_to_string(sb.pacer_home().join("link/outbox.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("\"type\":\"task\"") && l.contains(A))
                .count()
        };
        assert_eq!(lines(&sb), 1);
        age_link_lock(&sb);
        let second = sb.serve();
        repaired(&sb, &second);
        // A recovery that only deleted the receipt would leave the ledger without the task and
        // publish it again.
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(lines(&sb), 1, "the task event was published twice");
    }

    /// K5: the service dies after the receipt but before anything was appended.
    #[test]
    fn k5_killed_before_the_append_replays_the_batch_exactly_once() {
        let mut sb = off();
        sb.set_env("PACER_TEST_SEAM_PUMP", "after_prepare");
        seed(&sb, &task(&sb, A, "running", now() - 100.0));
        let mut first = sb.serve();
        assert!(dead(&mut first, &sb), "the seam did not fire");
        // Other publishers may have appended already; the pump's own batch has not.
        let text =
            fs::read_to_string(sb.pacer_home().join("link/outbox.jsonl")).unwrap_or_default();
        assert!(
            !text.contains("\"type\":\"budget\""),
            "the batch was appended before the seam"
        );
        age_link_lock(&sb);
        let second = sb.serve();
        repaired(&sb, &second);
        let tasks = fs::read_to_string(sb.pacer_home().join("link/outbox.jsonl"))
            .unwrap()
            .lines()
            .filter(|l| l.contains("\"type\":\"budget\""))
            .count();
        assert_eq!(tasks, 1, "the replayed batch appears once");
    }
}

/// S2.4: with no presenter, a recovered task notification is posted through the OS command (a
/// stub first on `PATH`; no real notification is ever shown), the argv carries the text as plain
/// arguments, the delivery is recorded, and the recovery handoff is cleared.
#[test]
fn s2_4_a_recovered_notification_without_a_presenter_goes_to_the_os_command() {
    let sb = off();
    fs::write(
        sb.pacer_home().join("settings.json"),
        r#"{"notifications":"all"}"#,
    )
    .unwrap();
    let log = sb.scratch("os-notify").join("argv.log");
    let record = format!(
        "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done\nexit 0\n",
        log.display()
    );
    for name in ["osascript", "notify-send"] {
        sb.stub_script(name, &record);
    }
    let link = sb.pacer_home().join("link");
    fs::create_dir_all(&link).unwrap();
    let handoff = link.join("pump-notifications.json");
    fs::write(
        &handoff,
        json!([{"type":"task","data":{"id":A,"state":"failed","updatedAt":now() - 5.0,
            "goal":"Fix \"the\" thing"}}])
        .to_string(),
    )
    .unwrap();
    let service = sb.serve();
    assert!(
        sb.wait_until(Duration::from_secs(30), || {
            fs::read_to_string(&log).is_ok_and(|t| t.contains("Task failed"))
        }),
        "the OS command was not run: {:?}",
        fs::read_to_string(&log)
    );
    let argv = fs::read_to_string(&log).unwrap();
    if cfg!(target_os = "macos") {
        assert!(argv.starts_with("-e\non run argv\n"), "{argv}");
    } else {
        // Another notification (such as a signed-out account) may be logged first; the stub log is shared.
        assert!(argv.contains("--\nTask failed\n"), "{argv}");
    }
    assert!(argv.contains("Fix \"the\" thing"), "{argv}");
    assert!(
        sb.wait_until(Duration::from_secs(20), || !handoff.exists()),
        "the handoff was never cleared"
    );
    assert!(
        fs::read_to_string(sb.pacer_home().join("state/notified.json"))
            .unwrap()
            .contains(&format!("task:{A}:failed"))
    );
    drop(service);
}

/// S2.4 B3: every sandbox resolves the OS notification commands to recording stubs, so no
/// scenario can reach the real desktop notifier.
#[test]
fn s2_4_a_sandbox_resolves_the_os_notifiers_to_its_stubs() {
    let sb = off();
    for name in ["osascript", "notify-send"] {
        let out = sb.run_on_path("sh", &["-c", &format!("command -v {name}")]);
        let found = out.stdout.trim().to_owned();
        assert_eq!(
            found,
            sb.stubs_dir().join(name).to_string_lossy(),
            "{name} resolves outside the sandbox"
        );
    }
}
