//! An agent whose terminal host died. The host alone may stop its agent while it lives; without
//! one, the process is known only by what the host saved when it started it: the pid and the time
//! it was born (`child`, `child.identity`). A pid is never enough, since it may name another
//! process by now, and a question that could not be asked is never taken for "it is gone".
use nix::{
    errno::Errno,
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};
use pacer_foundation::Ctx;
use pacer_sessions::{
    dirs::session_directory,
    process_evidence::Evidence,
    run::{RunState, read_run},
};
use serde_json::Value;
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// What is known about a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Life {
    Gone,
    Alive,
    /// The system could not be asked, or what was saved cannot be read.
    Unknown,
}

type Ask<'a> = &'a dyn Fn(i32) -> std::io::Result<Evidence>;

fn absent(pid: i32) -> bool {
    kill(Pid::from_raw(pid), None) == Err(Errno::ESRCH)
}

/// The agent of a run: its pid, which is also its process group, and its birth.
struct Saved {
    pid: i32,
    identity: Option<Evidence>,
}

/// `Ok(None)`: no agent was ever started in this run.
fn saved(dir: &Path) -> Result<Option<Saved>, ()> {
    let file = dir.join("child.identity");
    let identity = Evidence::load(&file).ok();
    let pid = match std::fs::read_to_string(dir.join("child")) {
        Ok(text) => Some(text.trim().parse::<i32>().map_err(|_| ())?),
        // The identity is written first. A terminal's child leads its own group.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match &identity {
            Some(saved) => Some(saved.group),
            None if file.exists() => return Err(()),
            None => None,
        },
        Err(_) => return Err(()),
    };
    match pid {
        None => Ok(None),
        Some(pid) if pid > 1 => Ok(Some(Saved { pid, identity })),
        Some(_) => Err(()),
    }
}

fn life(agent: &Saved, ask: Ask<'_>) -> Life {
    if absent(agent.pid) {
        return Life::Gone;
    }
    let Some(saved) = &agent.identity else {
        return Life::Unknown;
    };
    match ask(agent.pid) {
        Ok(now) if now.birth == saved.birth => Life::Alive,
        // Another process has its number.
        Ok(_) => Life::Gone,
        Err(_) if absent(agent.pid) => Life::Gone,
        Err(_) => Life::Unknown,
    }
}

/// Whether the run's agent is still the process that was started.
pub fn agent(dir: &Path) -> Life {
    agent_with(dir, &Evidence::read)
}

/// Why nothing may start in the checkout of an interactive task that ended: its last agent was
/// never confirmed gone (a stop given up on, R46), and it works there still.
pub fn unconfirmed(ctx: &Ctx, task: &Value) -> Option<&'static str> {
    if task["interactive"] != true {
        return None;
    }
    let dir = session_directory(ctx, task["id"].as_str().unwrap_or_default());
    let gone = match dir {
        Ok(None) => true,
        Ok(Some(dir)) => read_run(&dir).exit.is_some() || agent(&dir) == Life::Gone,
        Err(_) => false,
    };
    (!gone).then_some(
        "The task's last agent is not confirmed gone; end it before continuing in its checkout",
    )
}

fn agent_with(dir: &Path, ask: Ask<'_>) -> Life {
    match saved(dir) {
        Ok(None) => Life::Gone,
        Ok(Some(agent)) => life(&agent, ask),
        Err(()) => Life::Unknown,
    }
}

/// Whether the host is gone, as far as the system can be asked. `state` says "not alive" also when
/// `ps` failed.
pub fn host_gone(state: &RunState) -> bool {
    host_gone_with(state, &Evidence::read)
}

fn host_gone_with(state: &RunState, ask: Ask<'_>) -> bool {
    if state.alive {
        return false;
    }
    match state.pid.and_then(|pid| i32::try_from(pid).ok()) {
        Some(pid) if pid > 1 => absent(pid) || ask(pid).is_ok(),
        _ => true,
    }
}

/// Stops an agent that has no host: TERM to its group, then KILL after `grace`. Its birth is
/// checked right before each signal. The check and the signal are two calls, so a process that
/// ends in between and whose number is given out again at once is the accepted remainder.
pub fn stop_agent(dir: &Path, grace: Duration) -> Life {
    stop_agent_with(dir, grace, &Evidence::read)
}

fn stop_agent_with(dir: &Path, grace: Duration, ask: Ask<'_>) -> Life {
    let agent = match saved(dir) {
        Ok(Some(agent)) => agent,
        Ok(None) => return Life::Gone,
        Err(()) => return Life::Unknown,
    };
    for signal in [Signal::SIGTERM, Signal::SIGKILL] {
        match life(&agent, ask) {
            Life::Alive => {}
            other => return other,
        }
        let pid = Pid::from_raw(agent.pid);
        // What it started ends with it, when the group is provably its own.
        let own_group = agent
            .identity
            .as_ref()
            .is_some_and(|i| i.group == agent.pid);
        let _ = if own_group {
            killpg(pid, signal)
        } else {
            kill(pid, signal)
        };
        let until = Instant::now() + grace;
        while Instant::now() < until {
            if life(&agent, ask) == Life::Gone {
                return Life::Gone;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    life(&agent, ask)
}

#[cfg(test)]
mod tests;
