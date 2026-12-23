//! One look at a live run at a time (`progressPoller`, `src/exec/direct.ts`): its phase, its
//! activity, whether it began or stopped waiting for a person, and what may end it.
use crate::{Kind, clock, end, end::End, screen};
use pacer_sessions::{params::valid_session_id, run::RunState};
use serde_json::Value;
use std::path::Path;

/// `execution.idle_after_min`, `idle_fail_min` and `transient_retry_min`, in seconds.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub idle_after: f64,
    pub idle_fail: f64,
    pub transient: f64,
}

impl Limits {
    pub fn of(execution: &Value) -> Self {
        let seconds = |key: &str, or: f64| execution[key].as_f64().unwrap_or(or) * 60.0;
        Self {
            idle_after: seconds("idle_after_min", 10.0),
            idle_fail: seconds("idle_fail_min", 30.0),
            transient: seconds("transient_retry_min", 10.0),
        }
    }
}

/// The run this watches.
pub struct Subject<'a> {
    pub kind: Kind,
    pub agent: &'a str,
    pub dir: &'a Path,
    pub started_at: f64,
}

#[derive(Debug)]
pub struct Seen {
    pub phase: &'static str,
    pub activity: &'static str,
    /// A person is typing.
    pub driving: bool,
    /// When a file of the worktree last changed, once one did.
    pub changed_at: Option<f64>,
    /// The agent's own session id, once its hooks named it.
    pub session: Option<String>,
    /// It began (true) or stopped waiting for a person.
    pub waits: Option<bool>,
    /// It just became idle, after this many quiet minutes.
    pub idle: Option<f64>,
    /// Something changed, or the last write is ten seconds old.
    pub write: bool,
    pub ends: Option<(End, String)>,
}

pub struct Watcher {
    limits: Limits,
    screen: screen::Watch,
    git_at: f64,
    fingerprint: Option<String>,
    changed_at: f64,
    resumed_at: f64,
    waiting: bool,
    driving: bool,
    phase: &'static str,
    activity: &'static str,
    written_at: f64,
}

impl Watcher {
    /// `waiting`: the record says an earlier service life saw the run wait.
    pub fn new(limits: Limits, waiting: bool) -> Self {
        Self {
            limits,
            screen: screen::Watch::default(),
            git_at: 0.0,
            fingerprint: None,
            changed_at: 0.0,
            resumed_at: 0.0,
            waiting,
            driving: false,
            phase: "",
            activity: "",
            written_at: 0.0,
        }
    }

    /// `fingerprint` reads the worktree's state; it is asked at most every 30 seconds.
    pub fn look(
        &mut self,
        run: &Subject<'_>,
        s: &RunState,
        now: f64,
        fingerprint: impl FnOnce() -> Option<String>,
    ) -> Seen {
        let reporting = run.kind == Kind::Reporting;
        let driving = clock::human_driving(s, now);
        let status = clock::status(s);
        let turn_ended = status == Some("turn-ended");
        if (self.waiting && !turn_ended && status != Some("needs-input"))
            || (self.driving && !driving)
        {
            self.resumed_at = now;
        }
        self.driving = driving;
        let mut progressed = false;
        if reporting && now - self.git_at >= 30.0 {
            self.git_at = now;
            let next = fingerprint();
            progressed = self.fingerprint.is_some() && next.is_some() && next != self.fingerprint;
            if progressed {
                self.changed_at = now;
            }
            self.fingerprint = next.or(self.fingerprint.take());
        }
        let quiet = now
            - [
                s.last_output_at.unwrap_or(0.0),
                clock::reported_at(s),
                self.resumed_at,
                run.started_at,
                self.changed_at,
            ]
            .into_iter()
            .fold(0.0, f64::max);
        // A reporting run that ended its turn without a report waits for someone after a while.
        let needs_input = status == Some("needs-input")
            || (reporting && turn_ended && !driving && quiet >= 120.0);
        let phase = if needs_input {
            "needs-input"
        } else if driving || turn_ended {
            "working"
        } else if s.stdout_bytes == 0 && now - run.started_at < 60.0 {
            "starting"
        } else if quiet >= self.limits.idle_after {
            "idle"
        } else {
            "working"
        };
        let activity = end::activity(s);
        let waits = (needs_input != self.waiting).then_some(needs_input);
        self.waiting = needs_input;
        let idle =
            (reporting && phase == "idle" && self.phase != "idle").then(|| (quiet / 60.0).round());
        let write =
            phase != self.phase || activity != self.activity || now - self.written_at >= 10.0;
        if write {
            self.written_at = now;
        }
        (self.phase, self.activity) = (phase, activity);
        let ends = (reporting && !driving)
            .then(|| {
                let window = self.limits.transient;
                self.screen
                    .look(run.agent, run.dir, s, progressed, window, now)
            })
            .flatten()
            .or_else(|| {
                let silent = reporting && !driving && !needs_input && !turn_ended;
                (silent && quiet >= self.limits.idle_fail).then(|| (End::Idle, String::new()))
            });
        Seen {
            phase,
            activity,
            driving,
            changed_at: (self.changed_at > 0.0).then_some(self.changed_at),
            session: std::fs::read_to_string(run.dir.join("agent-session-id"))
                .ok()
                .map(|id| id.trim().to_owned())
                .filter(|id| valid_session_id(id)),
            waits,
            idle,
            write,
            ends,
        }
    }
}

#[cfg(test)]
mod tests;
