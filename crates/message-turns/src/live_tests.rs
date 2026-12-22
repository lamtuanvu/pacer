#![allow(clippy::unwrap_used)]
//! `liveTick` against a stub session host that speaks the 1.2 delivery protocol.
use super::*;
use crate::live::{LiveDeps, live_tick_task};
use pacer_session_host::type_in::TypeTiming;
use pacer_sessions::{framing::WireDecoder, run::RunState};
use std::{
    io::{Read, Write},
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const ID: &str = "t-20261211-000000-abcd";

/// What the stub host does when pacer asks to deliver.
#[derive(Clone, Copy)]
enum Host {
    Grant,
    Refuse,
    /// A 1.1 host: control is taken and released, not granted per delivery.
    Legacy,
}

struct Session {
    typed: Arc<Mutex<Vec<u8>>>,
}

/// The run state the stub reports: the `state` file's word is the agent's report status, and a
/// `controller` file names a viewer holding the terminal.
fn state(dir: &Path) -> RunState {
    let word = std::fs::read_to_string(dir.join("state")).unwrap_or_default();
    let controller = std::fs::read_to_string(dir.join("controller")).ok();
    RunState {
        controller,
        session_minor: Some(2),
        interactive: Some(true),
        report: (word != "ended")
            .then(|| json!({"status": word.trim(), "summary": "s", "at": 1.0})),
        last_input_at: None,
        last_human_input_at: None,
        pid: Some(1),
        started_at: Some(1.0),
        exit: None,
        stdout_bytes: 0,
        stderr_bytes: 0,
        last_output_at: Some(2.0),
        alive: word != "ended",
    }
}

fn deps() -> LiveDeps {
    LiveDeps {
        timing: TypeTiming {
            submit_delay: std::time::Duration::ZERO,
            timeout: std::time::Duration::from_secs(2),
        },
        read_state: state,
    }
}

fn session(dir: &Path, host: Host) -> Session {
    let typed = Arc::new(Mutex::new(Vec::new()));
    let listener = UnixListener::bind(dir.join("session.sock")).unwrap();
    let bytes = typed.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            serve(stream, host, &bytes);
        }
    });
    Session { typed }
}

fn reply(s: &mut std::os::unix::net::UnixStream, kind: u8, body: Value) {
    let _ = s.write_all(&pacer_sessions::framing::wire(kind, body.to_string().as_bytes()).unwrap());
}

fn serve(mut s: std::os::unix::net::UnixStream, host: Host, typed: &Mutex<Vec<u8>>) {
    let mut decoder = WireDecoder::default();
    let mut buf = [0u8; 4096];
    while let Ok(n) = s.read(&mut buf) {
        if n == 0 {
            return;
        }
        for f in decoder.push(&buf[..n]).unwrap() {
            let body: Value = serde_json::from_slice(&f.data).unwrap_or(Value::Null);
            match f.kind {
                1 if matches!(host, Host::Legacy) => {
                    reply(&mut s, 5, json!({"controller": null, "versions": [1, 1]}))
                }
                8 => reply(&mut s, 5, json!({"controller": "cli:pacer", "you": true})),
                9 => reply(&mut s, 5, json!({"controller": null, "you": false})),
                1 => reply(&mut s, 5, json!({"controller": null, "versions": [2, 2]})),
                13 if body["done"] == true => reply(&mut s, 15, json!({"ok": true})),
                13 if body["cancel"] == true => {}
                13 => match host {
                    Host::Grant => reply(&mut s, 14, json!({})),
                    Host::Legacy => {}
                    Host::Refuse => reply(
                        &mut s,
                        15,
                        json!({"ok": false, "reason": "a person is typing"}),
                    ),
                },
                10 => typed.lock().unwrap().extend_from_slice(&f.data),
                _ => {}
            }
        }
    }
}

fn setup(extra: Value, strategy: Option<&str>) -> (tempfile::TempDir, Ctx, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let run = dir.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(
        run.join("interactive.json"),
        r#"{"interactionMode":"conversation"}"#,
    )
    .unwrap();
    std::fs::write(run.join("state"), "turn-ended").unwrap();
    if let Some(yaml) = strategy {
        std::fs::write(dir.path().join("strategy.yaml"), yaml).unwrap();
    }
    let mut t = json!({"id": ID, "rev": 1, "state": "running", "createdAt": 1.0,
        "interactionMode": "conversation", "conversation": {"activity": "idle"},
        "brief": {"goal": "g", "repo": "/r"}, "attempts": [], "origin": "external:claude-code",
        "run": {"dir": run, "attempt": 1, "executor": "claude-code", "startedAt": 1.0}});
    t.as_object_mut()
        .unwrap()
        .extend(extra.as_object().cloned().unwrap_or_default());
    TaskStore::open(dir.path())
        .unwrap()
        .insert(&t, 1.0)
        .unwrap();
    let mut ctx = Ctx::from_env();
    ctx.pacer_home = dir.path().to_path_buf();
    ctx.now = 10.0;
    (dir, ctx, run)
}

fn send(ctx: &Ctx, from: &str, body: &str) -> Value {
    let mut store = open(ctx).unwrap();
    let to = format!("task:{ID}");
    let new = messages::NewMessage {
        task_id: Some(ID),
        root_id: &to,
        from,
        to: &to,
        kind: "message",
        body,
        reply_to: None,
        request_id: None,
        held: false,
    };
    messages::insert(&mut store, &new, ctx.now).unwrap().0
}

fn task(ctx: &Ctx) -> Value {
    open(ctx).unwrap().read(ID).unwrap().unwrap()
}

fn pending(ctx: &Ctx) -> usize {
    messages::pending_for(&mut open(ctx).unwrap(), &format!("task:{ID}"))
        .unwrap()
        .len()
}

fn typed(s: &Session) -> String {
    String::from_utf8_lossy(&s.typed.lock().unwrap()).into_owned()
}

fn tick(ctx: &Ctx) {
    live_tick_task(ctx, ID, &deps()).unwrap();
}

#[test]
fn a_running_conversation_answers_live_and_an_ended_one_is_unavailable() {
    let (_d, ctx, _) = setup(json!({}), None);
    send(&ctx, "human", "hi");
    assert_eq!(
        deliver(&ctx, &format!("task:{ID}"), None, Source::default()).unwrap()["delivery"],
        "live"
    );
    assert_eq!(pending(&ctx), 1);
    open(&ctx)
        .unwrap()
        .update(ID, 1, 11.0, |t| t["state"] = json!("done"))
        .unwrap();
    assert_eq!(
        deliver(&ctx, &format!("task:{ID}"), None, Source::default()).unwrap()["delivery"],
        "live_unavailable"
    );
}

#[test]
fn messages_are_typed_between_turns_in_order_as_one_quiet_turn() {
    let (_d, ctx, run) = setup(json!({}), None);
    let host = session(&run, Host::Grant);
    for (i, body) in ["first note", "second note", "third note"]
        .iter()
        .enumerate()
    {
        // Ids carry the millisecond they were sent in; later sends sort later.
        send(
            &Ctx {
                now: ctx.now + i as f64,
                ..ctx.clone()
            },
            "human",
            body,
        );
    }
    // Mid-turn: nothing is typed.
    std::fs::write(run.join("state"), "running").unwrap();
    tick(&ctx);
    assert!(typed(&host).is_empty());
    assert_eq!(pending(&ctx), 3);
    std::fs::write(run.join("state"), "turn-ended").unwrap();
    tick(&ctx);
    let text = typed(&host);
    assert!(
        text.starts_with("\x1b[200~") && text.ends_with("\x1b[201~\r"),
        "{text:?}"
    );
    let at = |s: &str| text.find(s).unwrap();
    assert!(at("first note") < at("second note") && at("second note") < at("third note"));
    assert!(!text.contains("runs headless"));
    let t = task(&ctx);
    assert_eq!(t["liveTurn"]["id"], format!("{ID}#live.1"));
    assert_eq!(pending(&ctx), 0);
    assert_eq!(
        messages::turns_for_task(&mut open(&ctx).unwrap(), ID).unwrap(),
        1
    );
    // A second message waits for the turn in flight to end.
    send(&ctx, "human", "and more");
    let before = typed(&host);
    tick(&ctx);
    assert_eq!(typed(&host), before);
    assert_eq!(pending(&ctx), 1);
}

#[test]
fn a_finished_turn_reports_once_and_the_next_message_is_typed() {
    let (_d, ctx, run) = setup(json!({}), None);
    let host = session(&run, Host::Grant);
    send(&ctx, "human", "hello");
    tick(&ctx);
    let turn = task(&ctx)["liveTurn"]["id"].as_str().unwrap().to_owned();
    // The old turn-ended status does not finish the turn.
    tick(&ctx);
    assert!(task(&ctx)["liveTurn"].is_object());
    std::fs::write(run.join("transcript-report.md"), "Checked it; all good.").unwrap();
    let status = run.join("session-status.json");
    std::fs::write(&status, "{}").unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&status)
        .unwrap()
        .set_modified(later)
        .unwrap();
    tick(&ctx);
    tick(&ctx);
    let mut store = open(&ctx).unwrap();
    let reports = messages::inbox(&mut store, "external:claude-code", false, None).unwrap();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0]["body"], "Checked it; all good.");
    assert_eq!(reports[0]["requestId"], format!("report:{turn}"));
    let human = messages::inbox(&mut store, "human", false, None).unwrap();
    assert_eq!(human.len(), 1);
    assert_eq!(human[0]["requestId"], format!("report:{turn}:human"));
    drop(store);
    assert!(task(&ctx).get("liveTurn").is_none());
    send(&ctx, "human", "next");
    tick(&ctx);
    assert!(typed(&host).contains("next"));
    assert_eq!(task(&ctx)["liveTurn"]["id"], format!("{ID}#live.2"));
}

#[test]
fn a_viewer_holding_control_blocks_delivery_and_the_messages_stay_pending() {
    let (_d, ctx, run) = setup(json!({}), None);
    let host = session(&run, Host::Grant);
    send(&ctx, "human", "hello");
    std::fs::write(run.join("controller"), "app:desktop").unwrap();
    tick(&ctx);
    assert!(typed(&host).is_empty());
    assert_eq!(pending(&ctx), 1);
    assert_eq!(task(&ctx)["liveBlocked"], "viewer");
    std::fs::remove_file(run.join("controller")).unwrap();
    tick(&ctx);
    assert!(typed(&host).contains("hello"));
    assert!(task(&ctx).get("liveBlocked").is_none());
}

#[test]
fn a_host_that_refuses_the_window_puts_the_messages_back_with_the_reason() {
    let (_d, ctx, run) = setup(json!({}), None);
    let host = session(&run, Host::Refuse);
    send(&ctx, "human", "hello");
    tick(&ctx);
    assert!(typed(&host).is_empty());
    assert_eq!(pending(&ctx), 1);
    let error = &task(&ctx)["liveError"];
    assert_eq!(error["message"], "Not delivered: a person is typing");
    assert!(task(&ctx).get("liveTurn").is_none());
    assert_eq!(
        messages::turns_for_task(&mut open(&ctx).unwrap(), ID).unwrap(),
        0
    );
}

#[test]
fn an_unreachable_session_releases_the_messages_and_records_the_error() {
    let (_d, ctx, _run) = setup(json!({}), None);
    send(&ctx, "human", "hello");
    tick(&ctx);
    assert_eq!(pending(&ctx), 1);
    assert!(task(&ctx)["liveError"]["message"].is_string());
    assert!(task(&ctx).get("liveTurn").is_none());
}

#[test]
fn an_ended_session_and_a_closed_task_get_nothing_typed() {
    let (_d, ctx, run) = setup(json!({}), None);
    let host = session(&run, Host::Grant);
    send(&ctx, "human", "hello");
    std::fs::write(run.join("state"), "ended").unwrap();
    tick(&ctx);
    assert!(typed(&host).is_empty());
    assert_eq!(pending(&ctx), 1);
    std::fs::write(run.join("state"), "turn-ended").unwrap();
    open(&ctx)
        .unwrap()
        .update(ID, 1, 11.0, |t| t["msgClosed"] = json!(true))
        .unwrap();
    tick(&ctx);
    assert!(typed(&host).is_empty());
}

#[test]
fn a_large_body_is_written_to_a_file_and_a_short_prompt_is_typed() {
    let (_d, ctx, run) = setup(json!({}), None);
    let host = session(&run, Host::Grant);
    send(&ctx, "human", &"x".repeat(40 * 1024));
    tick(&ctx);
    let text = typed(&host);
    assert!(text.len() < 1024, "{}", text.len());
    let path = text.split('"').nth(1).unwrap();
    assert!(path.starts_with(run.to_str().unwrap()));
    assert!(
        std::fs::read_to_string(path)
            .unwrap()
            .contains(&"x".repeat(40 * 1024))
    );
}

#[test]
fn a_closed_policy_that_cannot_be_asked_holds_the_turn_and_nothing_is_typed() {
    let strategy = "planner: codex\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\nplugins:\n  policy:\n    mode: closed\n";
    let (_d, ctx, run) = setup(json!({}), Some(strategy));
    let host = session(&run, Host::Grant);
    send(&ctx, "external:claude-code", "please");
    // A closed policy with a plugin that is not there holds on every tick, and says so once.
    open(&ctx)
        .unwrap()
        .update(ID, 1, 11.0, |t| t["origin"] = json!("human"))
        .unwrap();
    tick(&ctx);
    tick(&ctx);
    assert!(typed(&host).is_empty());
    assert_eq!(pending(&ctx), 1);
    let held = messages::inbox(
        &mut open(&ctx).unwrap(),
        "external:claude-code",
        false,
        None,
    )
    .unwrap();
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0]["body"].as_str().unwrap().starts_with("[held]"));
}

#[test]
fn a_1_1_host_is_driven_with_take_and_release() {
    let (_d, ctx, run) = setup(json!({}), None);
    let host = session(&run, Host::Legacy);
    send(&ctx, "human", "legacy hello");
    tick(&ctx);
    assert!(typed(&host).contains("legacy hello"), "{:?}", typed(&host));
    assert_eq!(task(&ctx)["liveTurn"]["id"], format!("{ID}#live.1"));
    assert_eq!(pending(&ctx), 0);
}
