//! Native `_session` PTY host (`src/session/host.ts`).
use crate::{
    hub::{HostProtocol, Hub, HubHandlers, frame_type},
    pipe, pty,
    pty_reader::spawn_pty_reader,
    pty_writer::{queue_input, spawn_pty_writer},
    run_dir::WRAPPER_SH,
    socket,
};
use pacer_admission::WorkLease;
use pacer_sessions::{
    control::DeliveryTiming,
    env::native_terminal_env,
    files::{SessionLaunch, atomic_replace_with},
    framing::wire,
    masking::SecretMasker,
    recording_writer::Recording,
    reports::{ReportSource, clear_held_report, read_report, write_report},
    secrets::session_secrets,
    version::{ProcessIdentity, SESSION_PROTOCOL, write_session_version},
};
use pacer_store::{TaskStore, is_task_id, messages::parent_of};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::net::UnixListener;

#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::process::CommandExt;

const PTY_COLS: u16 = 120;
const PTY_ROWS: u16 = 40;
const DRAIN_TIMEOUT_MS: u64 = 250;

/// Post-exit drain window. `idle` ends the drain after a quiet period; `hard` bounds it even while
/// a background descendant keeps writing.
#[derive(Clone, Copy)]
struct DrainLimits {
    idle: Duration,
    hard: Duration,
}

const DEFAULT_DRAIN: DrainLimits = DrainLimits {
    idle: Duration::from_millis(DRAIN_TIMEOUT_MS),
    hard: Duration::from_secs(30),
};
const REPORT_POLL_MS: u64 = 100;
const KILL_GRACE_MS: u64 = 5000;

struct HostState {
    recording: Recording,
    pty_writer: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    pty_master: Option<pty::PtyMaster>,
    cols: u16,
    rows: u16,
    last_controller: Option<String>,
    viewers: usize,
    controller: Option<String>,
    active: Option<String>,
}

pub fn run_blocking(dir_arg: &str, env: HashMap<String, String>, version: &str) -> i32 {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("pacer: failed to start session host runtime: {err}");
            return 1;
        }
    };
    runtime.block_on(session_host(dir_arg, env, version))
}

pub fn launch_task_id(dir: &Path, launch: &SessionLaunch) -> Option<String> {
    if let Some(id) = launch.extra.get("taskId").and_then(Value::as_str)
        && is_task_id(id)
    {
        return Some(id.to_owned());
    }
    let parent_name = dir.parent()?.file_name()?.to_str()?;
    is_task_id(parent_name).then(|| parent_name.to_owned())
}

pub fn held_open_for_human(pacer_home: &Path, task_id: &str) -> bool {
    if !pacer_home.join("state/tasks.db").exists() && !pacer_home.join("tasks").is_dir() {
        return false;
    }
    let Ok(mut store) = TaskStore::open(pacer_home) else {
        return false;
    };
    let Ok(Some(task)) = store.read(task_id) else {
        return false;
    };
    let kind = task.get("kind").and_then(Value::as_str);
    let mode = task.get("interactionMode").and_then(Value::as_str);
    let interactive = task.get("interactive").and_then(Value::as_bool) == Some(true);
    if kind == Some("orchestrate") || !(mode == Some("conversation") || interactive) {
        return false;
    }
    parent_of(&mut store, &format!("task:{task_id}"))
        .ok()
        .flatten()
        .is_some_and(|parent| parent == "human")
}

pub async fn session_host(dir_arg: &str, env: HashMap<String, String>, version: &str) -> i32 {
    session_host_with_drain(dir_arg, env, version, DEFAULT_DRAIN).await
}

async fn session_host_with_drain(
    dir_arg: &str,
    mut env: HashMap<String, String>,
    version: &str,
    drain: DrainLimits,
) -> i32 {
    if let Some(sock) = dir_arg.strip_prefix("socket:") {
        return match pipe::pipe_session(Path::new(sock)).await {
            Ok(code) => code,
            Err(err) => {
                eprintln!("{err}");
                2
            }
        };
    }

    let dir = Path::new(dir_arg);
    let launch_bytes = match fs::read(dir.join("session.json")) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("pacer: failed to read session.json: {err}");
            return 2;
        }
    };
    let launch: SessionLaunch = match serde_json::from_slice(&launch_bytes) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("pacer: invalid session.json: {err}");
            return 2;
        }
    };

    let pacer_home = resolve_pacer_home(&launch, dir);
    let inherited = env
        .get("PACER_ADMISSION_DIR")
        .filter(|d| d.as_str() == dir_arg)
        .and_then(|_| env.get("PACER_ADMISSION_SESSION"))
        .filter(|s| !s.is_empty())
        .cloned();

    let lease = match inherited {
        Some(id) => WorkLease::resume(&pacer_home, &id),
        None => {
            let blocker = sha256_hex(dir_arg.as_bytes());
            match WorkLease::begin(&pacer_home, &blocker, "Executor session") {
                Ok(lease) => lease,
                Err(err) => {
                    eprintln!("pacer: admission lease failed: {err}");
                    return 2;
                }
            }
        }
    };
    if let Err(err) = lease.claim() {
        eprintln!("pacer: admission lease claim failed: {err}");
        return 2;
    }
    if let Err(err) = lease.attach_run_evidence(dir) {
        eprintln!("pacer: admission lease attach failed: {err}");
        return 2;
    }
    let _ = lease.mark_survivor();

    env.remove("PACER_ADMISSION_SESSION");
    env.remove("PACER_ADMISSION_DIR");
    env.remove("PACER_COMPLETION_NONCE");

    let held_open =
        launch_task_id(dir, &launch).is_some_and(|id| held_open_for_human(&pacer_home, &id));

    let completion_nonce = launch.completion_nonce.clone();
    let result =
        session_host_admitted(dir, &env, launch, &pacer_home, held_open, version, drain).await;

    let marker = format!("{}\n", completion_nonce.as_deref().unwrap_or(lease.id()));
    let _ = atomic_replace_with(&dir.join("admission.complete"), |f| {
        f.write_all(marker.as_bytes())
    });
    let _ = lease.finish();
    result
}

async fn session_host_admitted(
    dir: &Path,
    env: &HashMap<String, String>,
    mut launch: SessionLaunch,
    pacer_home: &Path,
    held_open: bool,
    version: &str,
    drain: DrainLimits,
) -> i32 {
    if launch.cwd.starts_with("~/") {
        let home = env.get("HOME").map(String::as_str).unwrap_or("");
        launch.cwd = Path::new(home)
            .join(&launch.cwd[2..])
            .to_string_lossy()
            .into_owned();
    }

    if fs::create_dir_all(dir).is_err() {
        eprintln!("pacer: failed to ensure run directory");
        return 2;
    }
    #[cfg(unix)]
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));

    let _ = atomic_write(dir, "pid", std::process::id().to_string().as_bytes());
    let _ = atomic_write(dir, "started", format!("{:.3}", now_secs()).as_bytes());
    let identity =
        WorkLease::current_process_identity().map(|(pid, boot_id, birth)| ProcessIdentity {
            pid,
            boot_id,
            birth,
        });
    let _ = write_session_version(dir, version, identity);
    let _ = write_private_empty(&dir.join("stdout"), true);
    let _ = write_private_empty(&dir.join("stderr"), true);

    let recording = Recording::create(dir, launch.cap_bytes, now_secs());
    let mut masker = SecretMasker::new(&session_secrets(env.iter(), pacer_home));

    let state = Arc::new(Mutex::new(HostState {
        recording,
        pty_writer: None,
        pty_master: None,
        cols: PTY_COLS,
        rows: PTY_ROWS,
        last_controller: None,
        viewers: 0,
        controller: None,
        active: None,
    }));

    let hub_slot: Arc<OnceLock<Arc<Hub>>> = Arc::new(OnceLock::new());
    let hub = Arc::new(build_hub(
        dir,
        launch.takeover == Some(true),
        launch.extra.get("terminal").and_then(Value::as_bool) == Some(true),
        version,
        &state,
        &hub_slot,
    ));
    let _ = hub_slot.set(Arc::clone(&hub));

    let _ = atomic_write(
        dir,
        "session.state",
        serde_json::json!({
            "viewers": 0,
            "controller": Value::Null,
            "active": Value::Null,
            "cols": PTY_COLS,
            "rows": PTY_ROWS,
        })
        .to_string()
        .as_bytes(),
    );

    let interactive = launch.interactive == Some(true);
    let pty_argv = build_pty_argv(dir, &launch.argv, interactive);
    let keep_color = launch.keep_color.clone().unwrap_or_default();
    let mut child_env = native_terminal_env(env.iter(), &keep_color);
    if launch.interaction_mode.as_deref() == Some("conversation") {
        // start_run adds private host bookkeeping after the caller composes
        // its environment. Scrub again at the actual child boundary.
        child_env.retain(|key, _| !key.starts_with("PACER_"));
        child_env.insert(
            "PACER_HOME".into(),
            pacer_home.to_string_lossy().into_owned(),
        );
        child_env.insert("PACER_ROLE".into(), "executor".into());
        child_env.insert("PACER_RUN_DIR".into(), dir.to_string_lossy().into_owned());
    }
    child_env.remove("PACER_HOST_LAUNCH_GATED");
    child_env.insert("PWD".into(), launch.cwd.clone());

    // A spawned host cannot create a PTY until its spawner has saved host identity.
    if env.get("PACER_HOST_LAUNCH_GATED").is_some_and(|v| v == "1") {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !dir.join("host.launch.commit").exists() {
            if tokio::time::Instant::now() >= deadline {
                return 1;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    #[cfg(unix)]
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
    #[cfg(unix)]
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

    let stop_channel = match crate::stop_control::HostStop::create(dir) {
        Ok(channel) => channel,
        Err(error) => {
            eprintln!("pacer: stop channel unavailable: {error}");
            return 1;
        }
    };
    let pty_spawned = pty::spawn(
        &pty_argv,
        Path::new(&launch.cwd),
        &child_env,
        PTY_COLS,
        PTY_ROWS,
    );

    let pty_child = match pty_spawned {
        Ok(child) => child,
        Err(err) => {
            lock_state(&state).recording.close();
            hub.destroy();
            if interactive || env.get("PACER_HOST_LAUNCH_GATED").is_some_and(|v| v == "1") {
                let mode = if interactive {
                    "interactive mode"
                } else {
                    "session"
                };
                let msg = format!("pacer: {mode} requires PTY support: {err}\n");
                let _ = write_private_bytes(&dir.join("stderr"), msg.as_bytes());
                let _ = atomic_write(
                    dir,
                    "session.ended",
                    format!("{:.3}", now_secs()).as_bytes(),
                );
                let _ = atomic_write(dir, "exit", b"127");
                return 127;
            }
            return run_pipe_fallback(dir, Path::new(&launch.cwd), &launch.argv, env).await;
        }
    };

    let (master, mut child, mut killer) = pty_child.into_parts();
    let child_pid = child.process_id();
    let persist_child = (|| -> io::Result<()> {
        let pid = child_pid.ok_or_else(|| io::Error::other("PTY child PID unavailable"))?;
        #[cfg(feature = "test-seams")]
        if env.contains_key("PACER_TEST_SESSION_IDENTITY") {
            let _ = atomic_write(dir, "test.spawned.child", pid.to_string().as_bytes());
        }
        #[cfg(feature = "test-seams")]
        if env
            .get("PACER_TEST_SESSION_IDENTITY")
            .is_some_and(|v| v == "child-probe")
        {
            return Err(io::Error::other("injected child identity probe failure"));
        }
        let evidence = pacer_sessions::process_evidence::Evidence::read(pid as i32)?;
        #[cfg(feature = "test-seams")]
        if env
            .get("PACER_TEST_SESSION_IDENTITY")
            .is_some_and(|v| v == "child-write")
        {
            return Err(io::Error::other("injected child identity write failure"));
        }
        evidence.save(&dir.join("child.identity"))?;
        atomic_write(dir, "child", pid.to_string().as_bytes())
    })();
    if let Err(error) = persist_child {
        eprintln!("pacer: failed to persist child identity: {error}");
        force_kill_child(child_pid, &mut *killer);
        let _ = child.wait();
        return 1;
    }
    let _ = write_private_bytes(&dir.join("session.host"), b"builtin");

    let reader = master.try_clone_reader().ok();
    let writer = master.take_writer().ok().map(spawn_pty_writer);
    {
        let mut guard = lock_state(&state);
        guard.pty_writer = writer;
        guard.pty_master = Some(master);
    }

    let mut out_eof = reader.is_none();
    let mut out_rx = match reader {
        Some(rdr) => spawn_pty_reader(rdr),
        None => tokio::sync::mpsc::channel::<Vec<u8>>(1).1,
    };

    let (listener, sock_path) = bind_session_socket(dir, env);
    let accept_handle = listener.map(|listener| {
        let hub_ref = Arc::clone(&hub);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                hub_ref.add(stream);
            }
        })
    });

    // Only this loop may reap the child. During stop we retain the unreaped
    // child until group escalation finishes, so its numeric identity cannot be reused.
    let mut child_poll = tokio::time::interval(Duration::from_millis(20));
    if let Err(error) = atomic_write(dir, "host.launch.ready", b"1") {
        eprintln!("pacer: failed to persist host readiness: {error}");
        force_kill_child(child_pid, &mut *killer);
        let _ = child.wait();
        return 1;
    }
    let poll_reports =
        interactive && launch.interaction_mode.as_deref() != Some("conversation") && !held_open;
    let mut report_interval = tokio::time::interval(Duration::from_millis(REPORT_POLL_MS));
    report_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut stopping = false;
    let mut escalation_deadline: Option<tokio::time::Instant> = None;
    let mut escalated = false;
    let exit_code: i32;

    loop {
        tokio::select! {
            _ = child_poll.tick() => {
                if !stopping && let Some(grace_ms) = stop_channel.requested_grace() {
                    stopping = true;
                    stop_child(child_pid, &mut *killer);
                    escalation_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(grace_ms));
                }
                if (!stopping || escalated) && let Ok(Some(status)) = child.try_wait() {
                    exit_code = status.exit_code() as i32;
                    break;
                }
            }
            maybe_chunk = out_rx.recv(), if !out_eof => match maybe_chunk {
                Some(chunk) => process_pty_chunk(dir, &state, &hub, &mut masker, &chunk),
                None => out_eof = true,
            },
            _ = report_interval.tick(), if poll_reports && !stopping => {
                if let Some(report) = read_report(dir)
                    && (report.status == "done" || report.status == "failed")
                {
                    stopping = true;
                    stop_child(child_pid, &mut *killer);
                    escalation_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(KILL_GRACE_MS));
                }
            }
            _ = async {
                match escalation_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            }, if escalation_deadline.is_some() && !escalated => {
                escalated = true;
                force_kill_child(child_pid, &mut *killer);
            }
            _ = async {
                #[cfg(unix)]
                if let Some(s) = sigterm.as_mut() {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            }, if !stopping => {
                stopping = true;
                stop_child(child_pid, &mut *killer);
                escalation_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(KILL_GRACE_MS));
            }
            _ = async {
                #[cfg(unix)]
                if let Some(s) = sigint.as_mut() {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            }, if !stopping => {
                stopping = true;
                stop_child(child_pid, &mut *killer);
                escalation_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(KILL_GRACE_MS));
            }
            _ = async {
                #[cfg(unix)]
                if let Some(s) = sighup.as_mut() {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            }, if !stopping => {
                stopping = true;
                stop_child(child_pid, &mut *killer);
                escalation_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(KILL_GRACE_MS));
            }
        }
    }

    let ended_at = now_secs();
    let _ = atomic_write(dir, "session.ended", format!("{ended_at:.3}").as_bytes());

    let drain_hard_deadline = tokio::time::Instant::now() + drain.hard;
    let mut drain_idle_deadline = tokio::time::Instant::now() + drain.idle;
    loop {
        let deadline = drain_idle_deadline.min(drain_hard_deadline);
        // Checked before every select: a descendant that writes continuously keeps the output
        // arm ready, and the sleep arm is then never polled.
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::select! {
            biased;
            maybe_chunk = out_rx.recv() => {
                match maybe_chunk {
                    Some(chunk) => {
                        process_pty_chunk(dir, &state, &hub, &mut masker, &chunk);
                        drain_idle_deadline = tokio::time::Instant::now() + drain.idle;
                    }
                    None => break,
                }
            }
            _ = tokio::time::sleep_until(deadline) => break,
        }
    }
    // Closing the receiver unblocks the reader thread, which then releases its PTY fd.
    drop(out_rx);

    {
        let mut guard = lock_state(&state);
        guard.pty_writer = None;
        guard.pty_master = None;
    }

    let flushed = masker.flush();
    if !flushed.is_empty() {
        let _ = write_private_empty(&dir.join("session.activity"), true);
        emit_output(&state, &hub, &flushed);
    }

    let result = if stopping { 143 } else { exit_code };
    let _ = atomic_write(dir, "exit", result.to_string().as_bytes());

    if let Some(handle) = accept_handle {
        handle.abort();
    }
    hub.end(result, Some(ended_at)).await;
    hub.destroy();
    lock_state(&state).recording.close();

    if let Some(sock) = sock_path {
        let _ = fs::remove_file(sock);
    }
    let _ = fs::remove_file(dir.join("session.sock.path"));

    result
}

fn build_hub(
    dir: &Path,
    takeover: bool,
    terminal: bool,
    version: &str,
    state: &Arc<Mutex<HostState>>,
    hub_slot: &Arc<OnceLock<Arc<Hub>>>,
) -> Hub {
    let snapshot_state = Arc::clone(state);
    let since_state = Arc::clone(state);
    let marker_state = Arc::clone(state);
    let changed_state = Arc::clone(state);
    let changed_dir = dir.to_path_buf();
    let release_dir = dir.to_path_buf();
    let input_state = Arc::clone(state);
    let input_dir = dir.to_path_buf();
    let resize_state = Arc::clone(state);
    let resize_dir = dir.to_path_buf();
    let resize_hub = Arc::clone(hub_slot);

    let handlers = HubHandlers {
        snapshot: Box::new(move || {
            let guard = lock_state(&snapshot_state);
            let snap = guard.recording.snapshot();
            let mut value = serde_json::to_value(snap).unwrap_or_else(|_| json!({}));
            if let Some(obj) = value.as_object_mut() {
                obj.insert("controller".into(), json!(guard.controller));
                obj.insert("active".into(), json!(guard.active));
                obj.insert("viewers".into(), json!(guard.viewers));
            }
            let payload = serde_json::to_vec(&value).unwrap_or_default();
            wire(frame_type::SNAPSHOT, &payload).unwrap_or_default()
        }),
        since: Box::new(move |from| {
            let guard = lock_state(&since_state);
            if guard.recording.enabled() {
                guard.recording.since(from)
            } else {
                None
            }
        }),
        marker: Box::new(move |kind, label| {
            let mut guard = lock_state(&marker_state);
            if guard.recording.enabled() {
                guard.recording.marker(kind, label, now_secs());
            }
        }),
        changed: Box::new(move |viewers, controller, active| {
            let controller = controller.map(str::to_owned);
            let active = active.map(str::to_owned);
            let (cols, rows, controller_changed) = {
                let mut guard = lock_state(&changed_state);
                let changed = guard.last_controller != controller;
                if changed {
                    guard.last_controller = controller.clone();
                }
                guard.viewers = viewers;
                guard.controller = controller.clone();
                guard.active = active.clone();
                (guard.cols, guard.rows, changed)
            };
            if controller_changed {
                let _ = write_private_empty(&changed_dir.join("session.activity"), true);
            }
            let _ = atomic_write(
                &changed_dir,
                "session.state",
                json!({
                    "viewers": viewers,
                    "controller": controller,
                    "active": active,
                    "cols": cols,
                    "rows": rows,
                })
                .to_string()
                .as_bytes(),
            );
        }),
        release: Box::new(move |label| {
            if takeover {
                let _ = write_report(
                    &release_dir,
                    "done",
                    &format!("Handed back by {label}"),
                    Some(ReportSource::User),
                );
            }
        }),
        input: Box::new(move |bytes, delivery| {
            if !bytes.is_empty() {
                let _ = write_private_empty(&input_dir.join("session.input"), true);
                if !delivery {
                    let _ = write_private_empty(&input_dir.join("session.human-input"), true);
                    if bytes[0] != 0x1b && bytes.contains(&b'\r') {
                        clear_held_report(&input_dir);
                    }
                }
            }
            {
                let guard = lock_state(&input_state);
                if let Some(writer) = guard.pty_writer.as_ref() {
                    queue_input(writer, bytes);
                }
            }
            let _ = write_private_empty(&input_dir.join("session.activity"), true);
        }),
        resize: Box::new(move |cols, rows| {
            let (viewers, controller, active) = {
                let mut guard = lock_state(&resize_state);
                if let Some(master) = guard.pty_master.as_ref() {
                    let _ = master.resize(cols, rows);
                }
                guard.recording.resize(cols, rows, now_secs());
                guard.cols = cols;
                guard.rows = rows;
                (
                    guard.viewers,
                    guard.controller.clone(),
                    guard.active.clone(),
                )
            };
            let _ = atomic_write(
                &resize_dir,
                "session.state",
                json!({
                    "viewers": viewers,
                    "controller": controller,
                    "active": active,
                    "cols": cols,
                    "rows": rows,
                })
                .to_string()
                .as_bytes(),
            );
            if let Some(hub) = resize_hub.get()
                && let Ok(payload) = serde_json::to_vec(&json!({ "cols": cols, "rows": rows }))
                && let Ok(frame) = wire(frame_type::RESIZE, &payload)
            {
                hub.broadcast(frame);
            }
        }),
    };

    Hub::new(
        Some(HostProtocol {
            pacer: version.to_owned(),
            versions: SESSION_PROTOCOL,
        }),
        DeliveryTiming::default(),
        terminal,
        handlers,
    )
}

fn process_pty_chunk(
    dir: &Path,
    state: &Arc<Mutex<HostState>>,
    hub: &Arc<Hub>,
    masker: &mut SecretMasker,
    raw: &[u8],
) {
    let _ = write_private_empty(&dir.join("session.activity"), true);
    let chunk = masker.push(raw);
    if chunk.is_empty() {
        return;
    }
    emit_output(state, hub, &chunk);
}

fn emit_output(state: &Arc<Mutex<HostState>>, hub: &Arc<Hub>, chunk: &[u8]) {
    let replies = {
        let mut guard = lock_state(state);
        guard.recording.output(chunk, now_secs())
    };
    if !replies.is_empty() {
        let guard = lock_state(state);
        for reply in &replies {
            if is_cursor_report(reply) {
                hub.answered_cursor_report();
            }
            if let Some(writer) = guard.pty_writer.as_ref() {
                queue_input(writer, reply.as_bytes());
            }
        }
    }
    if let Ok(frame) = wire(frame_type::OUTPUT, chunk) {
        hub.broadcast(frame);
    }
}

fn is_cursor_report(reply: &str) -> bool {
    let Some(rest) = reply.strip_prefix("\x1b[") else {
        return false;
    };
    let Some(rest) = rest.strip_suffix('R') else {
        return false;
    };
    let Some((row, col)) = rest.split_once(';') else {
        return false;
    };
    !row.is_empty()
        && row.bytes().all(|b| b.is_ascii_digit())
        && !col.is_empty()
        && col.bytes().all(|b| b.is_ascii_digit())
}

fn build_pty_argv(dir: &Path, argv: &[String], interactive: bool) -> Vec<String> {
    if interactive {
        return argv.to_vec();
    }
    let stdin_arg = if dir.join("stdin").exists() {
        dir.join("stdin").to_string_lossy().into_owned()
    } else {
        "/dev/null".to_owned()
    };
    let mut wrapped = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        "input=\"$1\"; shift; exec \"$@\" < \"$input\"".to_owned(),
        "pacer-session".to_owned(),
        stdin_arg,
    ];
    wrapped.extend(argv.iter().cloned());
    wrapped
}

/// Binds the viewer socket. A long run directory gets a short path under the host's `TMPDIR`
/// (its environment, not only the process's, so a test can place it in a private directory).
fn bind_session_socket(
    dir: &Path,
    env: &HashMap<String, String>,
) -> (Option<UnixListener>, Option<PathBuf>) {
    let base = env
        .get("TMPDIR")
        .filter(|path| path.starts_with('/'))
        .map_or_else(std::env::temp_dir, PathBuf::from);
    let Ok(sock_path) = socket::socket_path_in(dir, &base) else {
        return (None, None);
    };
    #[cfg(unix)]
    if let Ok(meta) = fs::symlink_metadata(&sock_path)
        && meta.file_type().is_socket()
    {
        let _ = fs::remove_file(&sock_path);
    }
    let Ok(listener) = UnixListener::bind(&sock_path) else {
        return (None, None);
    };
    #[cfg(unix)]
    if fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)).is_err() {
        drop(listener);
        let _ = fs::remove_file(&sock_path);
        return (None, None);
    }
    if sock_path != dir.join("session.sock") {
        let _ = write_private_bytes(
            &dir.join("session.sock.path"),
            sock_path.to_string_lossy().as_bytes(),
        );
    }
    (Some(listener), Some(sock_path))
}

async fn run_pipe_fallback(
    dir: &Path,
    cwd: &Path,
    argv: &[String],
    env: &HashMap<String, String>,
) -> i32 {
    for name in ["session.log", "session.log.1", "session.ckpt"] {
        let _ = fs::remove_file(dir.join(name));
    }
    let _ = write_private_bytes(&dir.join("session.host"), b"none");
    let script = dir.join("run.sh");
    if let Ok(mut file) = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o700)
        .open(&script)
    {
        let _ = file.write_all(WRAPPER_SH.as_bytes());
        #[cfg(unix)]
        let _ = file.set_permissions(fs::Permissions::from_mode(0o700));
    }

    let mut cmd = Command::new("/bin/sh");
    cmd.arg(&script)
        .arg(dir)
        .args(argv)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            eprintln!("pacer: failed to spawn pipe fallback: {err}");
            return 1;
        }
    };
    let pid = child.id();
    let mut wait_handle = tokio::task::spawn_blocking(move || child.wait());
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    #[cfg(unix)]
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
    #[cfg(unix)]
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

    loop {
        tokio::select! {
            res = &mut wait_handle => {
                return match res {
                    Ok(Ok(status)) => {
                        #[cfg(unix)]
                        {
                            use std::os::unix::process::ExitStatusExt;
                            status.code().unwrap_or_else(|| status.signal().map_or(1, |s| 128 + s))
                        }
                        #[cfg(not(unix))]
                        status.code().unwrap_or(1)
                    }
                    _ => 1,
                };
            }
            _ = async {
                #[cfg(unix)]
                if let Some(s) = sigterm.as_mut() {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => {
                kill_pid(pid, nix::sys::signal::Signal::SIGTERM);
            }
            _ = async {
                #[cfg(unix)]
                if let Some(s) = sigint.as_mut() {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => {
                kill_pid(pid, nix::sys::signal::Signal::SIGTERM);
            }
            _ = async {
                #[cfg(unix)]
                if let Some(s) = sighup.as_mut() {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => {
                kill_pid(pid, nix::sys::signal::Signal::SIGTERM);
            }
        }
    }
}

fn stop_child(pid: Option<u32>, killer: &mut dyn pty::ChildKiller) {
    if let Some(pid) = pid {
        kill_pid(pid, nix::sys::signal::Signal::SIGTERM);
    } else {
        let _ = killer.kill();
    }
}

fn force_kill_child(pid: Option<u32>, killer: &mut dyn pty::ChildKiller) {
    if let Some(pid) = pid {
        kill_pid(pid, nix::sys::signal::Signal::SIGKILL);
    } else {
        let _ = killer.kill();
    }
}

#[cfg(unix)]
fn kill_pid(pid: u32, signal: nix::sys::signal::Signal) {
    let Ok(raw) = i32::try_from(pid) else {
        return;
    };
    if raw <= 1 {
        return;
    }
    let p = nix::unistd::Pid::from_raw(raw);
    if nix::sys::signal::killpg(p, signal).is_err() {
        let _ = nix::sys::signal::kill(p, signal);
    }
}

fn resolve_pacer_home(launch: &SessionLaunch, dir: &Path) -> PathBuf {
    if let Some(home) = launch.pacer_home.as_deref().filter(|s| !s.is_empty()) {
        return PathBuf::from(home);
    }
    dir.parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn lock_state(state: &Arc<Mutex<HostState>>) -> std::sync::MutexGuard<'_, HostState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

fn atomic_write(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    atomic_replace_with(&dir.join(name), |f| f.write_all(bytes))
}

fn write_private_empty(path: &Path, truncate: bool) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true);
    if truncate {
        opts.truncate(true);
    }
    #[cfg(unix)]
    opts.mode(0o600);
    let file = opts.open(path)?;
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    let _ = file.set_modified(SystemTime::now());
    Ok(())
}

fn write_private_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(path)?;
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn pipe_fallback_removes_logs_sets_host_none_and_runs_wrapper() {
        let root = tempdir().unwrap();
        let dir = root.path().join("run");
        let work = root.path().join("work");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&work).unwrap();
        fs::write(dir.join("session.log"), b"old").unwrap();
        fs::write(dir.join("session.log.1"), b"old1").unwrap();
        fs::write(dir.join("session.ckpt"), b"oldckpt").unwrap();

        let argv = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "printf 'fallback-ok\\n'; exit 7".to_owned(),
        ];
        let mut env = HashMap::new();
        if let Ok(path) = std::env::var("PATH") {
            env.insert("PATH".into(), path);
        }
        let code = run_pipe_fallback(&dir, &work, &argv, &env).await;
        assert_eq!(code, 7);
        assert_eq!(
            fs::read_to_string(dir.join("session.host")).unwrap(),
            "none"
        );
        assert!(!dir.join("session.log").exists());
        assert!(!dir.join("session.log.1").exists());
        assert!(!dir.join("session.ckpt").exists());
        assert!(dir.join("run.sh").is_file());
        assert_eq!(
            fs::read_to_string(dir.join("stdout")).unwrap(),
            "fallback-ok\n"
        );
        assert_eq!(fs::read_to_string(dir.join("exit")).unwrap().trim(), "7");
    }

    #[tokio::test]
    async fn session_host_drains_large_burst_and_rotates_before_exit() {
        let root = tempdir().unwrap();
        let pacer_home = root.path().join("home");
        let dir = pacer_home.join("tasks").join("t-burst").join("run");
        let work = root.path().join("work");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&work).unwrap();

        let launch = serde_json::json!({
            "interactive": false,
            "argv": [
                "/bin/sh",
                "-c",
                "python3 -c \"import sys; sys.stdout.write(('BURST_' + 'X'*70 + '\\\\n') * 25000); sys.stdout.write('BURST_END\\\\n'); sys.stdout.flush()\""
            ],
            "cwd": work,
            "pacerHome": pacer_home,
            "capBytes": 512 * 1024,
        });
        fs::write(dir.join("session.json"), launch.to_string()).unwrap();

        let mut env = HashMap::new();
        for key in ["PATH", "HOME", "TMPDIR"] {
            if let Ok(val) = std::env::var(key) {
                env.insert(key.into(), val);
            }
        }
        let code = session_host(dir.to_str().unwrap(), env, "0.20.2").await;
        assert_eq!(code, 0);
        let stdout = fs::read_to_string(dir.join("stdout")).unwrap();
        assert!(
            stdout.contains("BURST_END"),
            "stdout truncated at {} bytes; tail={:?}",
            stdout.len(),
            &stdout[stdout.len().saturating_sub(120)..]
        );
        assert!(
            dir.join("session.log.1").is_file(),
            "expected rotated session.log.1"
        );
        assert!(dir.join("session.log").is_file());
        assert!(dir.join("session.ckpt").is_file());
    }

    /// Runs a non-interactive session over `argv` and returns its exit code and run directory.
    async fn run_child(
        root: &Path,
        argv: &str,
        drain: DrainLimits,
        limit: Duration,
    ) -> Option<(i32, PathBuf)> {
        let pacer_home = root.join("home");
        let dir = pacer_home.join("tasks").join("t-host").join("run");
        let work = root.join("work");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&work).unwrap();
        let launch = serde_json::json!({
            "interactive": false,
            "argv": ["/bin/sh", "-c", argv],
            "cwd": work,
            "pacerHome": pacer_home,
            "capBytes": 4 * 1024 * 1024,
        });
        fs::write(dir.join("session.json"), launch.to_string()).unwrap();
        let mut env = HashMap::new();
        for key in ["PATH", "HOME", "TMPDIR"] {
            if let Ok(val) = std::env::var(key) {
                env.insert(key.into(), val);
            }
        }
        let run = session_host_with_drain(dir.to_str().unwrap(), env, "0.20.2", drain);
        tokio::time::timeout(limit, run)
            .await
            .ok()
            .map(|code| (code, dir))
    }

    #[tokio::test]
    async fn child_that_never_reads_input_cannot_deadlock_output() {
        // Each OSC 11 query gets a reply written to the PTY input, which this child never reads.
        // The output is larger than the bounded reader queue, so the child blocks on output and
        // only the writer thread may block on input.
        let root = tempdir().unwrap();
        let argv = "python3 -c \"import sys, tty; tty.setraw(1); sys.stdout.write((chr(27)+']11;?'+chr(7))*20000); sys.stdout.write('Q'*700000); sys.stdout.write(chr(10)+'Q_END'+chr(10)); sys.stdout.flush()\"";
        let (code, dir) = run_child(root.path(), argv, DEFAULT_DRAIN, Duration::from_secs(60))
            .await
            .expect("session deadlocked: output stalled behind a blocked input write");
        assert_eq!(code, 0);
        assert!(
            fs::read_to_string(dir.join("stdout"))
                .unwrap()
                .contains("Q_END")
        );
        assert_eq!(fs::read_to_string(dir.join("exit")).unwrap().trim(), "0");
    }

    #[tokio::test]
    async fn background_writer_cannot_hold_the_drain_past_its_hard_cap() {
        // The child exits at once, but the background `yes` keeps the PTY open and writing.
        let root = tempdir().unwrap();
        let drain = DrainLimits {
            idle: Duration::from_millis(50),
            hard: Duration::from_millis(500),
        };
        let (code, dir) = run_child(
            root.path(),
            "(yes &); exit 0",
            drain,
            Duration::from_secs(20),
        )
        .await
        .expect("drain never reached its hard cap");
        assert_eq!(code, 0);
        assert_eq!(fs::read_to_string(dir.join("exit")).unwrap().trim(), "0");
        assert!(dir.join("admission.complete").is_file());
    }
}
