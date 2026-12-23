//! Recovery of one native attempt: gather the facts, decide ([`super::plan`]), act.
use super::{Facts, Plan, Report, STOP_DEADLINE_S, decide};
use crate::attempt::{Attached, AttemptRunner, Ready, settle, store, track};
use pacer_admission::{Blocker, BlockerKind, WorkLease, begin_work};
use pacer_exec::{
    client::AttemptClient,
    driver::{AgentDriver, DriverState},
    journal,
    launch::{Launch, read_exit, read_pid},
    procs::{Proc, group_exists, is_wrapper_command, table},
};
use pacer_foundation::Ctx;
use pacer_repos::Mode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Deserialize)]
struct Child {
    pgid: i32,
}

fn child_pgid(dir: &Path) -> Option<i32> {
    let bytes = std::fs::read(dir.join("child")).ok()?;
    serde_json::from_slice::<Child>(&bytes)
        .ok()
        .map(|c| c.pgid)
        .filter(|p| *p > 1)
}

/// The wrapper's pid when a live process runs this directory's wrapper command.
fn live_wrapper(rows: &[Proc], dir: &Path) -> Option<i32> {
    rows.iter()
        .find(|p| !p.is_dead() && is_wrapper_command(&p.command, dir))
        .map(|p| p.pid)
}

fn gather(task: &Value, dir: &Path, rows: &[Proc], now: f64) -> (Facts, Option<i32>) {
    let wrapper = live_wrapper(rows, dir);
    let pgid = child_pgid(dir);
    let requested = task["stopPending"]["requestedAt"].as_f64();
    let facts = Facts {
        wrapper_alive: wrapper.is_some(),
        exit: read_exit(dir),
        has_child: dir.join("child").exists(),
        started: dir.join("started").exists(),
        // Alive only if the group is provably this run's: an unrelated group that holds the
        // recorded id does not make the run look alive.
        group_alive: pgid.is_some_and(group_exists)
            && pacer_exec::orphan::run_group_alive(dir, rows),
        turn_sent: track::journal_has_turn(dir),
        gate_closed: track::gate_closed(dir),
        relaunched: task["relaunch"]["attempt"] == task["run"]["attempt"]
            && !task["relaunch"].is_null(),
        stop_pending: !task["stopPending"].is_null(),
        stop_expired: requested.is_some_and(|at| now - at > STOP_DEADLINE_S),
    };
    (facts, wrapper)
}

/// The attempt as the tracker and the settle know it, rebuilt from the record and the run
/// directory (the wrapper's `launch.json` names the driver and the working directory).
fn ready_from(
    runner: &AttemptRunner,
    ctx: &Ctx,
    task: &Value,
    dir: &Path,
    wrapper: Option<i32>,
) -> Result<Ready, String> {
    let inner = runner.inner();
    let launch = Launch::read(dir).map_err(|e| format!("launch.json: {e}"))?;
    let run = &task["run"];
    let executor = task["executor"]
        .as_str()
        .or(run["executor"].as_str())
        .unwrap_or("")
        .to_owned();
    let agent = inner
        .host
        .strategy()
        .ok()
        .and_then(|s| {
            pacer_routing::runner::resolve_runner(&s, &executor)
                .and_then(|r| r["agent"].as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| executor.clone());
    let started_at = run["startedAt"]
        .as_f64()
        .or(task["attemptStartedAt"].as_f64())
        .unwrap_or(ctx.now);
    let mode = if run["mode"] == "new" || task["placement"]["mode"] == "new" {
        Mode::New
    } else {
        Mode::Current
    };
    Ok(Ready {
        id: task["id"].as_str().unwrap_or("").to_owned(),
        attempt: run["attempt"].as_u64().unwrap_or(1) as usize,
        dir: dir.to_path_buf(),
        executor,
        agent,
        driver: launch.driver,
        model: task["pendingAttempt"]["model"].as_str().map(str::to_owned),
        account: task["pendingAttempt"]["usageAtStart"]["account"]
            .as_str()
            .unwrap_or("")
            .to_owned(),
        workdir: launch.cwd,
        mode,
        started_at,
        pid: wrapper
            .or_else(|| read_pid(dir))
            .or_else(|| run["pid"].as_i64().map(|p| p as i32))
            .unwrap_or(0),
        timeout_s: task["timeoutS"].as_f64().unwrap_or(1800.0),
        terminal: None,
    })
}

/// What the finished journal says, for an attempt that no tracker watched end.
fn offline_seen(runner: &AttemptRunner, ready: &Ready, driver: &dyn AgentDriver) -> track::Seen {
    let mut seen = track::Seen {
        timed_out: ready.dir.join(track::TIMED_OUT).exists(),
        ..track::Seen::default()
    };
    let mut state = DriverState(Value::Null);
    let mut question_since = None;
    let mut torn = 0;
    let _ = journal::each_from(
        &ready.dir,
        0,
        &mut |line| {
            for event in driver.decode(&line, &mut state) {
                track::handle(
                    runner.inner(),
                    ready,
                    &event,
                    &mut seen,
                    &mut question_since,
                    line.at as f64 / 1000.0,
                );
                seen.events.push(event);
            }
            true
        },
        &mut torn,
    );
    seen
}

/// A lease for an attempt whose original lease belonged to an earlier service life. It is the
/// same guard the launch holds: the desktop updater cannot swap the binary under the attempt.
pub(crate) fn lease_for(home: &Path, id: &str, dir: &Path) -> Option<WorkLease> {
    let lease = begin_work(
        home,
        Blocker {
            kind: BlockerKind::Task,
            id: id.into(),
            label: format!("Recovered task {id}"),
        },
    )
    .ok()?;
    lease.claim().ok()?;
    let _ = lease.attach_run_evidence(dir);
    Some(lease)
}

/// Moves a run directory out of the way so the same attempt number can be prepared again; the
/// evidence stays on disk next to it. Its control socket goes too.
/// Moves the attempt's directory aside and returns where it now is (the same path if the move
/// failed), so its receipt can be closed there once the outcome is committed.
fn archive_dir(dir: &Path, now: f64) -> PathBuf {
    if let Ok(socket) = pacer_exec::runtime::socket_path(dir) {
        let _ = std::fs::remove_file(socket);
    }
    if dir.exists() {
        let mut to = dir.as_os_str().to_owned();
        to.push(format!(".recovered-{}", now as i64));
        let to = PathBuf::from(to);
        if std::fs::rename(dir, &to).is_ok() {
            return to;
        }
    }
    dir.to_path_buf()
}

/// Archives the attempt's directory and closes its receipt there at once, before the outcome
/// is committed. Planning never reads an archived directory, so the after-commit rule of
/// `close_receipt` does not apply; closing it now means a failed commit or a crash after the
/// rename never leaves an archived run that blocks desktop updates until the next boot. The
/// wrapper and the agent's group are confirmed gone before every call.
fn archive_closed(dir: &Path, now: f64) {
    let archived = archive_dir(dir, now);
    if archived != dir {
        track::close_receipt(&archived);
    }
}

pub(crate) fn requeue(home: &Path, id: &str, now: f64) -> Result<(), String> {
    store::try_update(home, id, now, |t| {
        if t["state"] != "running" {
            return;
        }
        if let Some(m) = t.as_object_mut() {
            for k in [
                "pendingAttempt",
                "attemptStartedAt",
                "startIntent",
                "run",
                "executor",
                "runnerPid",
                "relaunch",
                "progress",
            ] {
                m.remove(k);
            }
        }
        t["state"] = json!("queued");
        t["queue"] = json!({"reason": "no_slot", "since": now});
    })
    .map(|_| ())
}

pub(super) fn task(runner: &AttemptRunner, ctx: &Ctx, task: &Value, report: &mut Report) {
    let inner = runner.inner();
    let id = task["id"].as_str().unwrap_or("").to_owned();
    let dir = PathBuf::from(task["run"]["dir"].as_str().unwrap_or(""));
    let Some(rows) = table() else {
        // Without a process table nothing can be decided safely: try again next tick.
        report.kept.push(id);
        return;
    };
    let (facts, wrapper) = gather(task, &dir, &rows, ctx.now);
    let plan = decide(&facts);
    match plan {
        Plan::Attach => attach(runner, ctx, task, &dir, wrapper, report),
        Plan::Finish | Plan::Lost | Plan::Unverified => {
            settle_gone(runner, ctx, task, &dir, wrapper, plan, report);
        }
        Plan::Relaunch | Plan::Requeue | Plan::StoppedBeforeRun => {
            let Some(_guard) = inner.claim_active(&id) else {
                return;
            };
            // An agent group that outlived its wrapper is stopped first, under R46's guard.
            let reaped = wrapper.is_some_and(|p| inner.reaper.ended(p).is_some());
            if facts.group_alive
                && !matches!(
                    pacer_exec::orphan::stop_orphaned_run_seen(
                        &dir,
                        Duration::from_secs(5),
                        &|| true,
                        reaped || wrapper.is_none(),
                        // Recovery never saw the wrapper die: the wrapper's own files bound it.
                        None,
                    ),
                    pacer_exec::orphan::Orphan::Settled | pacer_exec::orphan::Orphan::NotOurs
                )
            {
                report.kept.push(id);
                return;
            }
            archive_closed(&dir, ctx.now);
            if let Some(lease) = inner.take_kept_lease(&id) {
                crate::attempt::release(ctx, &lease, &id);
            }
            match plan {
                Plan::StoppedBeforeRun => {
                    match settle::settle_stopped_without_run(&inner.home, &id, None) {
                        Ok(()) => {
                            crate::attempt::run_ended(inner, &id);
                            report.stopped.push(id)
                        }
                        Err(_) => report.kept.push(id),
                    }
                }
                Plan::Requeue => match requeue(&inner.home, &id, ctx.now) {
                    Ok(()) => report.requeued.push(id),
                    Err(_) => report.kept.push(id),
                },
                _ => {
                    drop(_guard);
                    relaunch(runner, ctx, task, report);
                }
            }
        }
    }
}

/// R45 "No `started` and no wrapper": the same attempt number is prepared again, once. The exec
/// gate guarantees that no agent ran, so nothing is repeated.
fn relaunch(runner: &AttemptRunner, ctx: &Ctx, task: &Value, report: &mut Report) {
    let inner = runner.inner();
    let id = task["id"].as_str().unwrap_or("").to_owned();
    let attempt = task["run"]["attempt"].clone();
    let written = store::try_update(&inner.home, &id, ctx.now, |t| {
        if t["state"] != "running" {
            return;
        }
        if let Some(m) = t.as_object_mut() {
            for k in [
                "pendingAttempt",
                "attemptStartedAt",
                "startIntent",
                "runnerPid",
            ] {
                m.remove(k);
            }
        }
        t["relaunch"] = json!({"attempt": attempt, "at": ctx.now});
        t["run"]["state"] = json!("reserved");
        if let Some(m) = t["run"].as_object_mut() {
            m.remove("pid");
            m.remove("startedAt");
        }
    });
    let Ok(current) = written else {
        report.kept.push(id);
        return;
    };
    match runner.launch_reserved(ctx, &current) {
        Ok(()) => report.relaunched.push(id),
        Err(_) => {
            // The launch could not even begin: the task goes back in the queue.
            let _ = requeue(&inner.home, &id, ctx.now);
            report.requeued.push(id);
        }
    }
}

/// A live wrapper: connect, take the lease, and let a tracker fold the journal again.
fn attach(
    runner: &AttemptRunner,
    ctx: &Ctx,
    task: &Value,
    dir: &Path,
    wrapper: Option<i32>,
    report: &mut Report,
) {
    let inner = runner.inner();
    let id = task["id"].as_str().unwrap_or("").to_owned();
    let Some(guard) = inner.claim_active(&id) else {
        return;
    };
    let ready = match ready_from(runner, ctx, task, dir, wrapper) {
        Ok(r) => r,
        Err(e) => {
            crate::activity::record(ctx, crate::activity::Note::RecoveryFailed, &id, &e);
            report.kept.push(id);
            return;
        }
    };
    // A wrapper whose socket cannot be reached three times in a row is broken (design §3.5):
    // it is stopped, its group killed, and the task queued again; never a retry loop.
    let socket = pacer_exec::runtime::socket_path(dir).ok();
    let mut client: Option<AttemptClient> = None;
    for n in 0..3 {
        if let Some(s) = &socket
            && let Ok(c) = AttemptClient::connect(s)
        {
            client = Some(c);
            break;
        }
        if dir.join("exit").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200 * (n + 1)));
    }
    let exited = dir.join("exit").exists();
    if client.is_none() && !exited {
        if track::ensure_stopped(inner, &ready) && track::stop_agent_group(inner, dir, ready.pid) {
            drop(guard);
            let Some(_g) = inner.claim_active(&id) else {
                return;
            };
            // Not archived: the receipt is closed only once the outcome is committed (see
            // `close_receipt`).
            if !task["stopPending"].is_null() {
                if settle::settle_stopped_without_run(&inner.home, &id, None).is_ok() {
                    track::close_receipt(dir);
                }
                report.stopped.push(id);
            } else {
                archive_closed(dir, ctx.now);
                let _ = requeue(&inner.home, &id, ctx.now);
                report.requeued.push(id);
            }
        } else {
            report.kept.push(id);
        }
        return;
    }
    // R45 "No `started`... a live wrapper found by scan": adopt it, recording what the
    // service died before it could.
    if task["run"]["state"] == "reserved" {
        store::update(&inner.home, &id, ctx.now, |t| {
            t["run"]["state"] = json!("spawned");
            t["run"]["pid"] = json!(ready.pid);
            t["run"]["startedAt"] = json!(ready.started_at);
            if t["placement"]["mode"].is_string() {
                t["run"]["mode"] = t["placement"]["mode"].clone();
            }
        });
    }
    let held = inner
        .take_kept_lease(&id)
        .or_else(|| lease_for(&inner.home, &id, dir));
    let task = store::read(&inner.home, &id).unwrap_or_else(|| task.clone());
    match runner.track(
        ctx,
        &task,
        Attached {
            ready,
            held,
            guard,
            client,
            start: track::Start::Reattach,
        },
    ) {
        Ok(()) => report.attached.push(id),
        Err(_) => report.kept.push(id),
    }
}

/// The wrapper is gone: settle from its receipt and the journal (`Finish`), as lost with exit
/// 137 (`Lost`, R44), or as an unverified stop after the 600 s deadline (R46). The agent's own
/// group is stopped first where it is still there (R1-N1).
fn settle_gone(
    runner: &AttemptRunner,
    ctx: &Ctx,
    task: &Value,
    dir: &Path,
    wrapper: Option<i32>,
    plan: Plan,
    report: &mut Report,
) {
    let inner = runner.inner();
    let id = task["id"].as_str().unwrap_or("").to_owned();
    let Some(guard) = inner.claim_active(&id) else {
        return;
    };
    let ready = match ready_from(runner, ctx, task, dir, wrapper) {
        Ok(r) => r,
        Err(e) => {
            crate::activity::record(ctx, crate::activity::Note::RecoveryFailed, &id, &e);
            report.kept.push(id);
            return;
        }
    };
    let confirmed = if plan == Plan::Unverified {
        // Past the deadline an unconfirmed stop is settled as such: the lease stays, so the
        // desktop updater still sees the process it could not confirm gone.
        let _ =
            track::ensure_stopped(inner, &ready) && track::stop_agent_group(inner, dir, ready.pid);
        false
    } else {
        track::stop_agent_group(inner, dir, ready.pid)
    };
    if plan != Plan::Unverified && !confirmed {
        track::stuck(inner, ctx, &ready);
        report.kept.push(id);
        return;
    }
    let Some(driver) = pacer_agents::registry().get(&ready.driver) else {
        report.kept.push(id);
        return;
    };
    let mut seen = offline_seen(runner, &ready, driver.as_ref());
    seen.lost = plan == Plan::Lost;
    seen.unverified = plan == Plan::Unverified;
    seen.stopped = !task["stopPending"].is_null();
    let failure = std::fs::read_to_string(dir.join("failure"))
        .ok()
        .filter(|f| !f.is_empty());
    let code = match plan {
        Plan::Unverified => 143,
        _ => read_exit(dir).unwrap_or(137),
    };
    let current = store::read(&inner.home, &id).unwrap_or_else(|| task.clone());
    // A stop that landed before the agent was given any work: no executor ran (FIX16).
    let ok = if seen.stopped && !seen.unverified && !track::journal_has_turn(dir) {
        settle::settle_stopped_without_run(&inner.home, &id, Some(&ready.executor)).is_ok()
    } else {
        settle::settle(inner, ctx, &current, &ready, seen, code, failure.as_deref())
    };
    // After the commit only, and never for an unverified stop (R46; see `close_receipt`).
    if ok && plan != Plan::Unverified {
        track::close_receipt(dir);
        // The lease a tracker that could not finish left with supervision goes with the
        // committed outcome. An unverified stop keeps it (R46).
        if let Some(lease) = inner.take_kept_lease(&id) {
            crate::attempt::release(ctx, &lease, &id);
        }
    }
    drop(guard);
    if ok {
        crate::attempt::run_ended(inner, &id);
        report.settled.push(id);
    } else {
        report.kept.push(id);
    }
}
