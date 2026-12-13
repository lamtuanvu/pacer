//! Supervised run directory preparation, spawn, and termination (`src/supervisor/run.ts`, `wrapper.ts`).
use pacer_admission::WorkLease;
use pacer_config::strategy::load_strategy;
use pacer_sessions::run::read_run;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::time::Instant;

pub const WRAPPER_SH: &str = "#!/bin/sh\n\
# pacer attempt wrapper v1\n\
D=\"$1\"; shift\n\
# Bookkeeping files are private; the agent keeps the umask the wrapper was started with.\n\
pacer_umask=$(umask)\n\
umask 077\n\
pacer_admission=\"${PACER_COMPLETION_NONCE:-$PACER_ADMISSION_SESSION}\"\n\
unset PACER_ADMISSION_SESSION PACER_ADMISSION_DIR PACER_COMPLETION_NONCE\n\
echo $$ > \"$D/pid.tmp\" && /bin/mv \"$D/pid.tmp\" \"$D/pid\"\n\
/bin/date +%s > \"$D/started\"\n\
child=\"\"\n\
finish() {\n\
  echo \"$1\" > \"$D/exit.tmp\" && /bin/mv \"$D/exit.tmp\" \"$D/exit\"\n\
  if [ -n \"$pacer_admission\" ]; then\n\
    printf '%s\\n' \"$pacer_admission\" > \"$D/admission.complete.$pacer_admission.tmp\" && /bin/mv \"$D/admission.complete.$pacer_admission.tmp\" \"$D/admission.complete\"\n\
  fi\n\
  exit \"$1\"\n\
}\n\
on_term() { if [ -n \"$child\" ]; then kill -TERM \"$child\" 2>/dev/null; wait \"$child\" 2>/dev/null; fi; finish 143; }\n\
trap on_term TERM INT HUP\n\
if [ -f \"$D/stdin\" ]; then (umask \"$pacer_umask\"; exec \"$@\") < \"$D/stdin\" > \"$D/stdout\" 2> \"$D/stderr\" & else (umask \"$pacer_umask\"; exec \"$@\") < /dev/null > \"$D/stdout\" 2> \"$D/stderr\" & fi\n\
child=$!\n\
LC_ALL=C /bin/ps -p \"$child\" -o ppid=,pgid=,lstart= > \"$D/child.identity\"\n\
echo \"$child\" > \"$D/child\"\n\
wait \"$child\"\n\
finish $?\n";

const STALE_RUN_FILES: &[&str] = &[
    "pid",
    "pid.tmp",
    "child",
    "child.identity",
    "host.identity",
    "host.stop.token",
    "host.stop.request",
    "host.launch.commit",
    "host.launch.ready",
    "started",
    "exit",
    "exit.tmp",
    "stdout",
    "stderr",
    "stdin",
    "session.log",
    "session.log.1",
    "session.ckpt",
    "session.ckpt.tmp",
    "session.sock",
    "session.sock.path",
    "session.host",
    "session.version",
    "session.json",
    "session.activity",
    "session.input",
    "session.human-input",
    "session.ended",
    "session.state",
    "session.state.tmp",
    "interactive.json",
    "report.json",
    "held-report.json",
    "completion.json",
    "session-status.json",
    "events.jsonl",
    "transcript-report.md",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMode {
    Pty,
    Pipe,
    Interactive,
}

#[derive(Debug, Clone, Default)]
pub struct RunSpec {
    pub dir: PathBuf,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub stdin: Option<String>,
    pub session: Option<SessionMode>,
    pub session_log_mb: Option<u64>,
    pub umask: Option<String>,
    pub keep_color: Vec<String>,
    pub terminal: bool,
    pub interaction_mode: Option<String>,
    pub task_id: Option<String>,
    pub takeover: Option<bool>,
    /// Override for the session host launcher argv prefix (`_session <dir>` is appended).
    /// Defaults to `[current_exe()]`.
    pub session_command: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopOptions {
    pub grace_ms: u64,
    pub pipe_only: bool,
    pub require_recorded_exit: bool,
}

impl Default for StopOptions {
    fn default() -> Self {
        Self {
            grace_ms: 5000,
            pipe_only: false,
            require_recorded_exit: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopResult {
    pub code: i64,
    pub killed: bool,
}

/// Wraps `argv` with `/bin/sh -c 'umask "$1" && shift && exec "$@"'` when `mask` is a valid 3–4 digit octal string.
pub fn with_umask(argv: &[String], mask: Option<&str>) -> Vec<String> {
    let Some(mask) = mask else {
        return argv.to_vec();
    };
    if !(3..=4).contains(&mask.len()) || !mask.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return argv.to_vec();
    }
    let mut out = Vec::with_capacity(argv.len() + 5);
    out.push("/bin/sh".into());
    out.push("-c".into());
    out.push("umask \"$1\" && shift && exec \"$@\"".into());
    out.push("pacer-umask".into());
    out.push(mask.into());
    out.extend(argv.iter().cloned());
    out
}

pub fn start_run(spec: &RunSpec) -> Result<u32, String> {
    let task_run = spec
        .dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .is_some_and(|n| n == "runs");

    let home = resolve_home(&spec.env);
    let pacer_home = resolve_pacer_home(&spec.dir, task_run, &spec.env, &home);

    let blocker_id = sha256_path(&spec.dir);
    let lease = WorkLease::begin(&pacer_home, &blocker_id, "Executor session")
        .map_err(|e| e.to_string())?;

    let result = (|| -> Result<u32, String> {
        fs::create_dir_all(&spec.dir).map_err(|e| e.to_string())?;
        for name in STALE_RUN_FILES {
            let path = spec.dir.join(name);
            if let Err(err) = fs::remove_file(&path)
                && err.kind() != io::ErrorKind::NotFound
            {
                let _ = fs::remove_dir_all(&path);
            }
        }

        let script = spec.dir.join("run.sh");
        write_private(&script, WRAPPER_SH.as_bytes(), 0o700).map_err(|e| e.to_string())?;
        if let Some(stdin) = &spec.stdin {
            write_private(&spec.dir.join("stdin"), stdin.as_bytes(), 0o600)
                .map_err(|e| e.to_string())?;
        }

        let (strategy_session, strategy_log_mb) = read_strategy_execution(&pacer_home);
        let interactive = spec.session == Some(SessionMode::Interactive);
        let report_token = if interactive {
            // Conversations report through session-status.json only. They have
            // no delegated report credential or hook authority (DROP13).
            let token = if spec.interaction_mode.as_deref() == Some("conversation") {
                None
            } else {
                Some(random_hex_32().map_err(|e| e.to_string())?)
            };
            let mut body = json!({});
            if let Some(token) = &token {
                body["reportToken"] = json!(token);
            }
            if let Some(mode) = &spec.interaction_mode {
                body["interactionMode"] = json!(mode);
            }
            let bytes = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
            write_private(&spec.dir.join("interactive.json"), &bytes, 0o600)
                .map_err(|e| e.to_string())?;
            token
        } else {
            None
        };

        let pty = interactive
            || spec
                .session
                .or(strategy_session)
                .is_some_and(|mode| mode == SessionMode::Pty);
        let argv = with_umask(&spec.argv, spec.umask.as_deref());
        let command = {
            set_mode(&spec.dir, 0o700).map_err(|e| e.to_string())?;
            if task_run && let Some(parent) = spec.dir.parent() {
                set_mode(parent, 0o700).map_err(|e| e.to_string())?;
            }
            let cap_bytes = spec
                .session_log_mb
                .or(strategy_log_mb)
                .unwrap_or(8)
                .saturating_mul(1024 * 1024);
            let mut session_json = json!({
                "interactive": interactive,
                "pipe": !pty,
                "argv": argv,
                "cwd": spec.cwd.to_string_lossy(),
                "pacerHome": pacer_home.to_string_lossy(),
                "capBytes": cap_bytes,
            });
            if let Some(mode) = &spec.interaction_mode {
                session_json["interactionMode"] = json!(mode);
            }
            if let Some(task_id) = &spec.task_id {
                session_json["taskId"] = json!(task_id);
            }
            if let Some(takeover) = spec.takeover {
                session_json["takeover"] = json!(takeover);
            }
            if spec.terminal {
                session_json["terminal"] = json!(true);
            }
            if !spec.keep_color.is_empty() {
                session_json["keepColor"] = json!(spec.keep_color);
            }
            let bytes = serde_json::to_vec(&session_json).map_err(|e| e.to_string())?;
            write_private(&spec.dir.join("session.json"), &bytes, 0o600)
                .map_err(|e| e.to_string())?;

            let mut host_cmd = match &spec.session_command {
                Some(prefix) if !prefix.is_empty() => prefix.clone(),
                _ => {
                    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                    // The host is this binary: record its version and protocol range before the
                    // spawn and before `pid`, so a reader never sees a running 1.2 host without
                    // `session.version` (that reads as an older, unsupported host). The host
                    // rewrites the file with its process identity once it starts. A custom host
                    // command (tests only) writes its own.
                    pacer_sessions::version::write_session_version(&spec.dir, HOST_VERSION, None)
                        .map_err(|e| e.to_string())?;
                    vec![exe.to_string_lossy().into_owned()]
                }
            };
            host_cmd.push("_session".into());
            host_cmd.push(spec.dir.to_string_lossy().into_owned());
            host_cmd
        };

        lease
            .attach_run_evidence(&spec.dir)
            .map_err(|e| e.to_string())?;
        let admission_bytes =
            serde_json::to_vec(&json!({ "lease": lease.id() })).map_err(|e| e.to_string())?;
        write_private(&spec.dir.join("admission.json"), &admission_bytes, 0o600)
            .map_err(|e| e.to_string())?;

        let (prog, rest) = command
            .split_first()
            .ok_or_else(|| "empty launch command".to_owned())?;
        let gated = spec.session_command.is_none();
        let mut cmd = Command::new(prog);
        cmd.args(rest)
            .current_dir(&spec.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env_clear()
            .envs(&spec.env)
            .env("HOME", &home)
            .env("PACER_HOME", &pacer_home)
            .env("PACER_ADMISSION_SESSION", lease.id())
            .env("PACER_ADMISSION_DIR", &spec.dir);
        if gated {
            cmd.env("PACER_HOST_LAUNCH_GATED", "1");
        }
        if let Some(token) = report_token {
            cmd.env("PACER_REPORT_TOKEN", token);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let pid = child.id();
        #[cfg(feature = "test-seams")]
        if spec.env.contains_key("PACER_TEST_SESSION_IDENTITY") {
            let _ = write_private(
                &spec.dir.join("test.spawned.host"),
                pid.to_string().as_bytes(),
                0o600,
            );
        }
        // Retain spawn ownership until every required identity is durable.
        let settled = (|| -> io::Result<()> {
            #[cfg(feature = "test-seams")]
            if spec
                .env
                .get("PACER_TEST_SESSION_IDENTITY")
                .is_some_and(|v| v == "host-probe")
            {
                return Err(io::Error::other("injected host identity probe failure"));
            }
            let evidence = pacer_sessions::process_evidence::Evidence::read(pid as i32)?;
            #[cfg(feature = "test-seams")]
            if spec
                .env
                .get("PACER_TEST_SESSION_IDENTITY")
                .is_some_and(|v| v == "host-write")
            {
                return Err(io::Error::other("injected host identity write failure"));
            }
            evidence.save(&spec.dir.join("host.identity"))?;
            if gated {
                write_private(&spec.dir.join("host.launch.commit"), b"1", 0o600)?;
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while !spec.dir.join("host.launch.ready").exists() {
                    if child.try_wait()?.is_some() {
                        return Err(io::Error::other(
                            "host exited before persisting child identity",
                        ));
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(io::Error::other("host identity readiness timed out"));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            #[cfg(feature = "test-seams")]
            if spec
                .env
                .get("PACER_TEST_SESSION_POST_SPAWN")
                .is_some_and(|v| v == "1")
            {
                return Err(io::Error::other("injected post-spawn pid write failure"));
            }
            write_private(&spec.dir.join("pid"), pid.to_string().as_bytes(), 0o600)
        })();
        if let Err(error) = settled {
            settle_failed_launch(&mut child, &spec.dir);
            retain_failed_host(child, spec.dir.clone());
            lease
                .finish_failed_launch(&spec.dir, pid)
                .map_err(|release| format!("{error}; failed-launch lease release: {release}"))?;
            return Err(error.to_string());
        }
        let owned = std::sync::Arc::new(std::sync::Mutex::new(child));
        let reaper = std::sync::Arc::clone(&owned);
        if let Err(error) = std::thread::Builder::new()
            .name("pacer-run-reaper".into())
            .spawn(move || {
                if let Ok(mut child) = reaper.lock() {
                    loop {
                        if matches!(child.try_wait(), Ok(Some(_))) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            })
        {
            if let Ok(mut child) = owned.lock() {
                settle_failed_launch(&mut child, &spec.dir);
            }
            lease
                .finish_failed_launch(&spec.dir, pid)
                .map_err(|release| format!("{error}; failed-launch lease release: {release}"))?;
            return Err(error.to_string());
        }
        Ok(pid)
    })();

    if result.is_err() {
        let _ = lease.finish();
    }
    result
}

// The foreground owns the Child until this bounded attempt returns. A pending
// host keeps its child ownership; reconciliation retries the authenticated request.
fn settle_failed_launch(child: &mut std::process::Child, dir: &Path) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    if crate::stop_control::request(dir, 0).is_err() {
        #[cfg(unix)]
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(child.id() as i32),
            nix::sys::signal::Signal::SIGTERM,
        );
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let pending = json!({"pid":child.id(),"reason":"Host did not confirm failed-launch cleanup; authenticated stop will be retried"});
    let _ = write_private(
        &dir.join("cleanup-pending.json"),
        pending.to_string().as_bytes(),
        0o600,
    );
}

fn retain_failed_host(mut child: std::process::Child, dir: PathBuf) {
    // This detached owner never signals a saved numeric child/group. It polls its
    // own host handle and retries only the capability request until the host exits.
    let _ = std::thread::Builder::new()
        .name("pacer-failed-host-reaper".into())
        .spawn(move || {
            loop {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    if dir.join("exit").exists() {
                        let _ = fs::remove_file(dir.join("cleanup-pending.json"));
                    } else {
                        let _ = crate::cleanup::settle(&dir);
                    }
                    break;
                }
                let _ = crate::stop_control::request(&dir, 0);
                std::thread::sleep(Duration::from_millis(250));
            }
        });
}

/// The version this binary's session host reports (`build.rs`: `PACER_BUILD_VERSION`, else the
/// workspace `package.json`), written as the provisional `session.version`.
pub const HOST_VERSION: &str = match option_env!("PACER_BUILD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

pub async fn stop_run(dir: &Path, grace_ms: u64) -> io::Result<StopResult> {
    stop_run_with(
        dir,
        StopOptions {
            grace_ms,
            ..Default::default()
        },
    )
    .await
}

/// Stop a host recovered from durable task evidence or a complete process table.
/// Authenticate the recovered host; child signalling belongs exclusively to that host.
pub async fn stop_run_recovered(dir: &Path, pid: i64, grace_ms: u64) -> io::Result<StopResult> {
    stop_run_inner(
        dir,
        StopOptions {
            grace_ms,
            ..Default::default()
        },
        Some(pid),
    )
    .await
}

pub async fn stop_run_with(dir: &Path, options: StopOptions) -> io::Result<StopResult> {
    stop_run_inner(dir, options, None).await
}

async fn stop_run_inner(
    dir: &Path,
    options: StopOptions,
    recovered: Option<i64>,
) -> io::Result<StopResult> {
    if !dir.join("exit").exists() && crate::cleanup::settle(dir)? {
        return Ok(StopResult {
            code: read_run(dir).exit.unwrap_or(127),
            killed: false,
        });
    }
    let file_pid = read_run(dir).pid;
    let mut selected = recovered.or(file_pid);
    if let Some(recovered) = recovered
        && file_pid.is_some_and(|file| file != recovered)
    {
        eprintln!(
            "pacer: contradictory host PID evidence in {}: file {:?}, recovered {recovered}",
            dir.display(),
            file_pid
        );
        let authenticates = |candidate: i64| {
            i32::try_from(candidate)
                .ok()
                .is_some_and(|pid| verify_stop_target(dir, pid).is_ok())
        };
        if authenticates(recovered) {
            // Repair the contradiction so reconciliation/resume does not repeatedly adopt
            // the stale file after the actual host has stopped.
            write_private(&dir.join("pid"), recovered.to_string().as_bytes(), 0o600)?;
        } else if let Some(file) = file_pid.filter(|pid| authenticates(*pid)) {
            selected = Some(file);
            eprintln!("pacer: recovered host refused; authenticated PID file retained");
        } else {
            return Err(io::Error::other(
                "contradictory host identities; neither authenticates",
            ));
        }
    }
    let read = || {
        let mut run = read_run(dir);
        run.pid = selected;
        run.alive = selected.is_some_and(|pid| pacer_sessions::run::wrapper_alive(pid, dir));
        run
    };
    let initial = read();
    if let Some(exit) = initial.exit {
        return Ok(StopResult {
            code: exit,
            killed: false,
        });
    }

    let now = Instant::now();
    // Legacy hosts forward TERM without scheduling escalation. Preserve the
    // historical five-second grace before the verified-child escalation below.
    let host_grace = if dir.join("session.json").exists() && !dir.join("host.stop.token").exists() {
        options.grace_ms.max(5000)
    } else {
        options.grace_ms
    };
    let mut deadline = now
        .checked_add(Duration::from_millis(host_grace))
        .unwrap_or_else(|| now + Duration::from_secs(86_400));
    let no_receipt =
        || -> io::Result<StopResult> { Err(io::Error::other("run stop has no confirmed exit")) };

    let Some(pid_i64) = initial.pid else {
        return no_receipt();
    };
    let Some(pid) = i32::try_from(pid_i64).ok().filter(|&p| p > 1) else {
        return no_receipt();
    };

    if !initial.alive {
        if !options.require_recorded_exit {
            return no_receipt();
        }
        return match wait_for_exit(dir, deadline).await {
            Some(code) => Ok(StopResult {
                code,
                killed: false,
            }),
            None => no_receipt(),
        };
    }

    // Failed-launch recovery cannot wait for child readiness from a stalled host.
    if dir.join("cleanup-pending.json").exists() && dir.join("host.stop.token").exists() {
        verify_stop_target(dir, pid)?;
        crate::stop_control::request(dir, options.grace_ms)?;
    }
    while !dir.join("child").exists() && Instant::now() < deadline {
        let now = read();
        if let Some(exit) = now.exit {
            return Ok(StopResult {
                code: exit,
                killed: false,
            });
        }
        if !now.alive {
            return match wait_for_exit(dir, deadline).await {
                Some(code) => Ok(StopResult {
                    code,
                    killed: false,
                }),
                None => no_receipt(),
            };
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let before_term = read();
    if let Some(exit) = before_term.exit {
        return Ok(StopResult {
            code: exit,
            killed: false,
        });
    }
    if !before_term.alive {
        return match wait_for_exit(dir, deadline).await {
            Some(code) => Ok(StopResult {
                code,
                killed: false,
            }),
            None => no_receipt(),
        };
    }

    verify_stop_target(dir, pid)?;
    if dir.join("host.stop.token").exists() {
        // Authenticated request: the host alone owns and signals the unreaped PTY child.
        crate::stop_control::request(dir, options.grace_ms)?;
    } else {
        kill_tree_term(pid);
        // Readiness waiting must not consume the legacy child's TERM grace.
        let now = Instant::now();
        deadline = now
            .checked_add(Duration::from_millis(host_grace))
            .unwrap_or_else(|| now + Duration::from_secs(86_400));
    }
    while Instant::now() < deadline {
        let now = read();
        if let Some(exit) = now.exit {
            return Ok(StopResult {
                code: exit,
                killed: false,
            });
        }
        if !now.alive {
            return match wait_for_exit(dir, deadline).await {
                Some(code) => Ok(StopResult {
                    code,
                    killed: false,
                }),
                None => no_receipt(),
            };
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    if dir.join("session.json").exists() {
        let mut killed = false;
        if !dir.join("host.stop.token").exists() && !dir.join("host.identity").exists() {
            verify_stop_target(dir, pid)?;
            let group = crate::legacy::child_group(dir, pid)?;
            // RUST-7 planner decision: the verified live TS host still parents
            // this child, so its unreaped PID pins the process-group identity.
            // Accept the residual identity-check-to-signal window (the host may
            // reap concurrently); never use this exception after host death.
            nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(group),
                nix::sys::signal::Signal::SIGKILL,
            )
            .map_err(io::Error::other)?;
            killed = true;
        }
        let receipt_deadline = Instant::now() + Duration::from_secs(2);
        if let Some(code) = wait_for_exit(dir, receipt_deadline).await {
            return Ok(StopResult { code, killed });
        }
        // Killing an unresponsive PTY host could orphan its child. Refuse instead.
        return Err(io::Error::other("host did not confirm child stop"));
    }
    let before_kill = read();
    if let Some(exit) = before_kill.exit {
        return Ok(StopResult {
            code: exit,
            killed: false,
        });
    }
    if !before_kill.alive {
        return no_receipt();
    }

    verify_stop_target(dir, pid)?;
    kill_tree_kill(pid);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let after = read();
    if let Some(exit) = after.exit {
        return Ok(StopResult {
            code: exit,
            killed: false,
        });
    }
    if after.alive {
        return Err(io::Error::other("host stop was not confirmed"));
    }
    if options.require_recorded_exit {
        return Err(io::Error::other("detached run stop has no recorded exit"));
    }
    write_private(&dir.join("exit"), b"137", 0o600)?;
    Ok(StopResult {
        code: 137,
        killed: true,
    })
}

// RUST-7 planner decision: TS supervisor/run.ts numerically signals host and child
// groups. Native hosts alone signal their unreaped children. Recovered HOST
// signals retain the accepted residual ps-birth/command check-to-signal window
// (including ps lstart second precision). The live legacy TS child exception is
// separately bounded and documented at the escalation site above.
fn verify_stop_target(dir: &Path, pid: i32) -> io::Result<()> {
    use pacer_sessions::process_evidence::Evidence;
    if !pacer_sessions::run::wrapper_alive(i64::from(pid), dir) {
        return Err(io::Error::other(
            "host identity unavailable; refusing to signal",
        ));
    }
    if !dir.join("host.identity").exists() {
        let saved = pacer_sessions::version::read_session_version(dir)
            .and_then(|v| v.identity)
            .ok_or_else(|| {
                io::Error::other(
                    "Legacy host has no verifiable session.version identity; refusing stop",
                )
            })?;
        let current = WorkLease::process_identity(pid as u32)
            .ok_or_else(|| io::Error::other("Legacy host identity unavailable; refusing stop"))?;
        if saved.pid != current.0 || saved.boot_id != current.1 || saved.birth != current.2 {
            return Err(io::Error::other(
                "Legacy host session.version identity changed; refusing stop",
            ));
        }
        // Same boot, birth, PID and run command checks as TS. Child escalation
        // additionally requires the legacy child evidence and live parent link.
        return Ok(());
    }
    let saved = Evidence::load(&dir.join("host.identity"))?;
    let current = Evidence::read(pid)?;
    if saved.birth != current.birth || saved.group != current.group {
        return Err(io::Error::other(
            "host identity changed; refusing to signal",
        ));
    }
    Ok(())
}

async fn wait_for_exit(dir: &Path, deadline: Instant) -> Option<i64> {
    loop {
        if let Some(exit) = read_run(dir).exit {
            return Some(exit);
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(unix)]
fn kill_tree_term(pid: i32) {
    kill_tree(pid, nix::sys::signal::Signal::SIGTERM);
}

#[cfg(unix)]
fn kill_tree_kill(pid: i32) {
    kill_tree(pid, nix::sys::signal::Signal::SIGKILL);
}

#[cfg(unix)]
fn kill_tree(pid: i32, signal: nix::sys::signal::Signal) {
    if pid <= 1 {
        return;
    }
    let raw = nix::unistd::Pid::from_raw(pid);
    let _ = nix::sys::signal::kill(raw, signal);
}

#[cfg(not(unix))]
fn kill_tree_term(_pid: i32) {}
#[cfg(not(unix))]
fn kill_tree_kill(_pid: i32) {}

fn resolve_home(env: &BTreeMap<String, String>) -> PathBuf {
    env.get("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn resolve_pacer_home(
    dir: &Path,
    task_run: bool,
    env: &BTreeMap<String, String>,
    home: &Path,
) -> PathBuf {
    if task_run
        && let Some(root) = dir
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
    {
        return root.to_path_buf();
    }
    env.get("PACER_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".pacer"))
}

fn read_strategy_execution(pacer_home: &Path) -> (Option<SessionMode>, Option<u64>) {
    let Ok(strategy) = load_strategy(pacer_home) else {
        return (None, None);
    };
    let execution = &strategy["execution"];
    let session = match execution.get("session").and_then(Value::as_str) {
        Some("pty") => Some(SessionMode::Pty),
        Some("pipe") => Some(SessionMode::Pipe),
        _ => None,
    };
    let log_mb = execution
        .get("session_log_mb")
        .or_else(|| execution.get("sessionLogMb"))
        .and_then(Value::as_u64)
        .filter(|&mb| (1..=256).contains(&mb));
    (session, log_mb)
}

fn sha256_path(path: &Path) -> String {
    let mut hasher = Sha256::new();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        hasher.update(path.as_os_str().as_bytes());
    }
    #[cfg(not(unix))]
    {
        hasher.update(path.to_string_lossy().as_bytes());
    }
    hex::encode(hasher.finalize())
}

fn random_hex_32() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(hex::encode(bytes))
}

fn write_private(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    let mut file = opts.open(path)?;
    set_mode(path, mode)?;
    file.write_all(bytes)?;
    Ok(())
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod cleanup_tests {
    use super::*;
    #[test]
    fn unresponsive_committed_host_returns_with_recoverable_cleanup_pending() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_owned();
        fs::write(dir.join("host.launch.commit"), "1").unwrap();
        let _channel = crate::stop_control::HostStop::create(&dir).unwrap();
        let child = Command::new("/bin/sh")
            .args([
                "-c",
                "trap '' TERM; while [ ! -f \"$1/release\" ]; do /bin/sleep 0.05; done",
                "stub",
            ])
            .arg(&dir)
            .spawn()
            .unwrap();
        let pid = child.id();
        let (send, recv) = std::sync::mpsc::channel();
        let worker_dir = dir.clone();
        let worker = std::thread::spawn(move || {
            let mut child = child;
            settle_failed_launch(&mut child, &worker_dir);
            let _ = send.send(());
            let _ = child.wait();
        });
        let result = recv.recv_timeout(Duration::from_secs(3));
        let pending = dir.join("cleanup-pending.json").exists();
        let request = dir.join("host.stop.request").exists();
        // The stub exits by its own control file. No post-reap PID cleanup.
        fs::write(dir.join("release"), "1").unwrap();
        worker.join().unwrap();
        assert!(result.is_ok(), "service wait was unbounded for host {pid}");
        assert!(pending, "missing recoverable cleanup state");
        assert!(request, "missing authenticated stop request");
        assert!(
            !dir.join("exit").exists(),
            "unresponsive host was falsely settled"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod cleanup_recovery_tests {
    use super::*;
    use pacer_sessions::{
        process_evidence::Evidence,
        version::{ProcessIdentity, write_session_version},
    };

    fn pending(dir: &Path, pid: u32, boot: &str, birth: &str) {
        fs::write(dir.join("pid"), pid.to_string()).unwrap();
        fs::write(
            dir.join("cleanup-pending.json"),
            json!({"pid":pid}).to_string(),
        )
        .unwrap();
        Evidence::read(pid as i32)
            .unwrap()
            .save(&dir.join("host.identity"))
            .unwrap();
        write_session_version(
            dir,
            HOST_VERSION,
            Some(ProcessIdentity {
                pid: pid as u64,
                boot_id: boot.into(),
                birth: birth.into(),
            }),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn cleanup_after_reboot_settles_failed_even_when_numeric_pids_exist() {
        let root = tempfile::tempdir().unwrap();
        let (pid, boot, birth) = WorkLease::current_process_identity().unwrap();
        // Existing durable session.version identity seam: simulate the prior boot.
        pending(root.path(), pid as u32, &format!("old-{boot}"), &birth);
        fs::write(root.path().join("child"), pid.to_string()).unwrap();
        Evidence::read(pid as i32)
            .unwrap()
            .save(&root.path().join("child.identity"))
            .unwrap();
        let result = stop_run_recovered(root.path(), pid as i64, 0)
            .await
            .unwrap();
        assert_eq!(result.code, 127);
        assert!(!root.path().join("cleanup-pending.json").exists());
    }

    #[tokio::test]
    async fn cleanup_reused_host_and_child_pids_settle_failed_without_signalling() {
        let root = tempfile::tempdir().unwrap();
        let (pid, boot, _) = WorkLease::current_process_identity().unwrap();
        pending(root.path(), pid as u32, &boot, "previous-start");
        let mut old = Evidence::read(pid as i32).unwrap();
        old.birth = "previous-start".into();
        old.save(&root.path().join("host.identity")).unwrap();
        old.save(&root.path().join("child.identity")).unwrap();
        fs::write(root.path().join("child"), pid.to_string()).unwrap();
        let result = stop_run_recovered(root.path(), pid as i64, 0)
            .await
            .unwrap();
        assert_eq!(result.code, 127);
        assert!(!root.path().join("cleanup-pending.json").exists());
    }

    #[tokio::test]
    async fn cleanup_dead_host_without_child_evidence_stays_ambiguous() {
        let root = tempfile::tempdir().unwrap();
        let (_, boot, birth) = WorkLease::current_process_identity().unwrap();
        let mut host = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = host.id();
        pending(root.path(), pid, &boot, &birth);
        host.kill().unwrap();
        host.wait().unwrap();
        assert!(
            stop_run_recovered(root.path(), pid as i64, 0)
                .await
                .is_err()
        );
        assert!(root.path().join("cleanup-pending.json").exists());
    }

    #[tokio::test]
    async fn cleanup_dead_host_with_matching_live_child_stays_pending() {
        let root = tempfile::tempdir().unwrap();
        let (_, boot, birth) = WorkLease::current_process_identity().unwrap();
        let mut host = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = host.id();
        pending(root.path(), pid, &boot, &birth);
        host.kill().unwrap();
        host.wait().unwrap();
        let child = std::process::id();
        fs::write(root.path().join("child"), child.to_string()).unwrap();
        Evidence::read(child as i32)
            .unwrap()
            .save(&root.path().join("child.identity"))
            .unwrap();
        assert!(
            stop_run_recovered(root.path(), pid as i64, 0)
                .await
                .is_err()
        );
        assert!(root.path().join("cleanup-pending.json").exists());
        assert!(!root.path().join("exit").exists());
    }
}
