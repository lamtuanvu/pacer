//! Pipe agent ownership: TERM, deadline, group KILL, then reap, all in this host.
use crate::stop_control::HostStop;
use pacer_foundation::fsutil::write_private;
use pacer_sessions::{files::SessionLaunch, process_evidence::Evidence};
use std::os::unix::{
    fs::OpenOptionsExt,
    process::{CommandExt, ExitStatusExt},
};
use std::{
    collections::HashMap,
    fs, io,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

pub(crate) async fn run(dir: &Path, launch: &SessionLaunch, env: &HashMap<String, String>) -> i32 {
    match owned_run(dir, launch, env).await {
        Ok(code) => code,
        Err(error) => {
            let _ = write_private(&dir.join("stderr"), error.to_string().as_bytes());
            let _ = write_private(&dir.join("exit"), b"127");
            127
        }
    }
}

async fn owned_run(
    dir: &Path,
    launch: &SessionLaunch,
    env: &HashMap<String, String>,
) -> io::Result<i32> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut int = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    let stop = HostStop::create(dir)?;
    if env.get("PACER_HOST_LAUNCH_GATED").is_some_and(|v| v == "1") {
        let end = tokio::time::Instant::now() + Duration::from_secs(10);
        while !dir.join("host.launch.commit").exists() {
            if tokio::time::Instant::now() >= end {
                return Err(io::Error::other("launch commit timed out"));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    let output = |name: &str| {
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(dir.join(name))
    };
    let stdin = if dir.join("stdin").exists() {
        Stdio::from(fs::File::open(dir.join("stdin"))?)
    } else {
        Stdio::null()
    };
    let (program, args) = launch
        .argv
        .split_first()
        .ok_or_else(|| io::Error::other("empty pipe argv"))?;
    let mut child = Command::new(program)
        .args(args)
        .current_dir(&launch.cwd)
        .env_clear()
        .envs(env)
        .env_remove("PACER_HOST_LAUNCH_GATED")
        .stdin(stdin)
        .stdout(output("stdout")?)
        .stderr(output("stderr")?)
        .process_group(0)
        .spawn()?;
    let pid = nix::unistd::Pid::from_raw(child.id() as i32);
    let signal = |s| {
        let _ = nix::sys::signal::killpg(pid, s);
    };
    let persist = (|| {
        Evidence::read(child.id() as i32)?.save(&dir.join("child.identity"))?;
        write_private(&dir.join("child"), child.id().to_string().as_bytes())?;
        write_private(&dir.join("host.launch.ready"), b"1")
    })();
    if let Err(error) = persist {
        signal(nix::sys::signal::Signal::SIGKILL);
        let _ = child.wait();
        return Err(error);
    }
    let mut deadline = None;
    let mut poll = tokio::time::interval(Duration::from_millis(10));
    let code = loop {
        let requested = tokio::select! {
            _ = term.recv(), if deadline.is_none() => Some(5000),
            _ = int.recv(), if deadline.is_none() => Some(5000),
            _ = hup.recv(), if deadline.is_none() => Some(5000),
            _ = poll.tick() => stop.requested_grace(),
        };
        if deadline.is_none()
            && let Some(grace) = requested
        {
            signal(nix::sys::signal::Signal::SIGTERM);
            deadline = Some(tokio::time::Instant::now() + Duration::from_millis(grace));
        }
        if let Some(end) = deadline {
            // Do not poll/reap during grace: the unreaped leader pins this group ID.
            if tokio::time::Instant::now() >= end {
                signal(nix::sys::signal::Signal::SIGKILL);
                let _ = child.wait();
                break 143;
            }
        } else {
            match child.try_wait() {
                Ok(Some(status)) => {
                    break status
                        .code()
                        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
                }
                Ok(None) => {}
                Err(error) => {
                    signal(nix::sys::signal::Signal::SIGKILL);
                    let _ = child.wait();
                    return Err(error);
                }
            }
        }
    };
    write_private(&dir.join("exit"), code.to_string().as_bytes())?;
    Ok(code)
}
