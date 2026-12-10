//! The tracker: one thread per attempt. It folds the agent's protocol, drives the done rule,
//! stop and the deadline, then settles the attempt (outcome, usage, fallback).
use super::{Inner, prepare::Ready, store, usage};
use pacer_exec::{
    client::AttemptClient,
    driver::{AgentDriver, AgentEvent, Coverage, DriverState, SessionRef, TurnInput, TurnStatus},
    frames::FromWrapper,
};
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(250);
const DONE_GRACE: Duration = Duration::from_secs(600);
const STOP_GRACE_MS: u64 = 10_000;

/// What the fold of one attempt found.
#[derive(Default)]
pub(super) struct Seen {
    pub events: Vec<AgentEvent>,
    pub ended: Option<TurnStatus>,
    pub final_text: Option<String>,
    pub limit_category: Option<String>,
    pub session: Option<String>,
    pub model: Option<String>,
    pub open: Vec<String>,
    pub timed_out: bool,
    pub stopped: bool,
    pub question_secs: f64,
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

fn connect(dir: &Path) -> Option<AttemptClient> {
    let start = Instant::now();
    let Ok(socket) = pacer_exec::runtime::socket_path(dir) else {
        return None;
    };
    loop {
        match AttemptClient::connect(&socket) {
            Ok(c) => return Some(c),
            Err(_) if start.elapsed() < Duration::from_secs(60) => {
                if dir.join("exit").exists() {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return None,
        }
    }
}

pub(super) fn run(inner: Arc<Inner>, ctx: Ctx, task: Value, ready: Ready) {
    let driver = pacer_agents::registry().get(&ready.driver);
    let mut seen = Seen::default();
    let mut exit: Option<i32> = None;
    let mut failure: Option<String> = None;
    if let (Some(driver), Some(mut client)) = (driver, connect(&ready.dir)) {
        let _ = client.hello(0);
        (exit, failure) = fold(
            &inner,
            &ready,
            &task,
            driver.as_ref(),
            &mut client,
            &mut seen,
        );
    }
    let code = exit
        .or_else(|| read(&ready.dir, "exit").trim().parse().ok())
        .unwrap_or(1);
    let failure = failure.or_else(|| {
        let f = read(&ready.dir, "failure");
        (!f.is_empty()).then_some(f)
    });
    super::settle::settle(&inner, &ctx, &task, &ready, seen, code, failure.as_deref());
}

fn fold(
    inner: &Inner,
    r: &Ready,
    task: &Value,
    driver: &dyn AgentDriver,
    client: &mut AttemptClient,
    seen: &mut Seen,
) -> (Option<i32>, Option<String>) {
    let mut state = DriverState(Value::Null);
    let mut sent = false;
    let started = Instant::now();
    let mut next_poll = Instant::now();
    let mut done_at: Option<Instant> = None;
    let mut stop_sent = false;
    let mut question_since: Option<Instant> = None;
    loop {
        let frame = match client.next(POLL) {
            Ok(f) => f,
            Err(_) => return (None, None),
        };
        match frame {
            Some(FromWrapper::Exit { code, failure }) => return (Some(code), failure),
            Some(FromWrapper::Error { code, message }) => {
                return (
                    None,
                    Some(json!({"code": code, "message": message}).to_string()),
                );
            }
            Some(FromWrapper::Live { .. }) if !sent => {
                sent = true;
                send_first(r, driver, client);
            }
            Some(FromWrapper::Line(line)) => {
                for event in driver.decode(&line, &mut state) {
                    handle(inner, r, &event, seen, &mut question_since);
                    if matches!(event, AgentEvent::TurnEnded { .. })
                        && seen.open.is_empty()
                        && done_at.is_none()
                    {
                        let _ = client.close();
                        done_at = Some(Instant::now());
                    }
                    seen.events.push(event);
                }
            }
            _ => {}
        }
        if Instant::now() < next_poll {
            continue;
        }
        next_poll = Instant::now() + Duration::from_millis(500);
        if let Some(since) = question_since {
            seen.question_secs += since.elapsed().as_secs_f64();
            question_since = Some(Instant::now());
        }
        let deadline = Duration::from_secs_f64(r.timeout_s + seen.question_secs);
        let stop_requested = store::read(&inner.home, &r.id)
            .is_some_and(|t| t.get("stopPending").is_some_and(|v| !v.is_null()));
        let grace_over = done_at.is_some_and(|d| d.elapsed() > DONE_GRACE);
        if !stop_sent && (stop_requested || started.elapsed() > deadline || grace_over) {
            if !stop_requested && grace_over {
                // Background work is cut off; the turn itself is complete.
            } else if !stop_requested {
                seen.timed_out = true;
            }
            seen.stopped = stop_requested;
            let _ = client.stop(STOP_GRACE_MS);
            stop_sent = true;
        }
        let _ = task;
    }
}

fn send_first(r: &Ready, driver: &dyn AgentDriver, client: &mut AttemptClient) {
    let start = Instant::now();
    let id = loop {
        let id = read(&r.dir, "harness-session");
        if !id.trim().is_empty() || start.elapsed() > Duration::from_secs(30) {
            break id.trim().to_owned();
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let text = read(&r.dir, "turn.txt");
    let _ = driver.send_turn(client, &SessionRef { id }, &TurnInput { text });
}

fn handle(
    inner: &Inner,
    r: &Ready,
    event: &AgentEvent,
    seen: &mut Seen,
    question_since: &mut Option<Instant>,
) {
    let now = pacer_foundation::ctx::unix_now();
    match event {
        AgentEvent::SessionStarted { id, model, .. } => {
            seen.session = Some(id.clone());
            seen.model = model.clone();
            store::update(&inner.home, &r.id, now, |t| {
                t["harnessSession"] = json!(id);
                t["pendingAttempt"]["harnessSession"] = json!(id);
                if let Some(m) = model {
                    t["pendingAttempt"]["model"] = json!(m);
                }
            });
        }
        AgentEvent::Request { id, kind, summary } => {
            seen.open.push(id.0.to_string());
            *question_since = Some(Instant::now());
            let _ = kind;
            store::update(&inner.home, &r.id, now, |t| {
                t["question"] = json!({"text": summary, "at": now});
            });
        }
        AgentEvent::RequestResolved { id } => {
            let key = id.0.to_string();
            seen.open.retain(|o| *o != key);
            if seen.open.is_empty() {
                *question_since = None;
                store::update(&inner.home, &r.id, now, |t| {
                    if let Some(m) = t.as_object_mut() {
                        m.remove("question");
                    }
                });
            }
        }
        AgentEvent::Retry { category, .. } => {
            if matches!(category.as_str(), "rate_limit" | "billing_error") {
                seen.limit_category = Some(category.clone());
            }
        }
        AgentEvent::TurnEnded { status, final_text } => {
            seen.ended = Some(status.clone());
            if final_text.is_some() {
                seen.final_text = final_text.clone();
            }
            if let TurnStatus::Failed { category, .. } = status
                && matches!(category.as_str(), "rate_limit" | "billing_error")
            {
                seen.limit_category = Some(category.clone());
            }
        }
        AgentEvent::Warning { category, text } => {
            let ctx = Ctx::with(
                inner.home.clone(),
                inner.home.clone(),
                Default::default(),
                now,
            );
            let _ = pacer_store::append_activity(
                &ctx,
                json!({"type": "agent_warning", "task": r.id, "text": format!("{category}: {text}")}),
            );
        }
        AgentEvent::Progress { .. } | AgentEvent::Usage { .. } => {}
    }
    let _ = Coverage::Unknown;
    let _ = usage::extractor_of;
}
