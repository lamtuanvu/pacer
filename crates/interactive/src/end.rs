//! When an interactive run ends (`supervise`, `src/supervisor/supervise.ts`) and what its report
//! says (`finishRun`, `src/exec/direct.ts`). Pure decisions; the runner reads and acts.
use crate::{Kind, clock};
use pacer_sessions::{reports, run::RunState};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The agent reported `done` (true) or `failed`.
    Reported(bool),
    /// The agent ended by itself, with this code.
    Exited(i64),
    Timeout,
    Stopped,
    Idle,
    /// Its own usage limit is on its screen.
    Limit,
    /// It kept retrying a provider error.
    Provider,
    /// The host vanished without an exit record.
    Lost,
}

/// What one look at the run knows besides its state.
#[derive(Debug, Clone, Copy, Default)]
pub struct Look {
    /// A person started this root and still owns its terminal: reports, idleness and deadlines
    /// do not end it.
    pub held: bool,
    pub stop_requested: bool,
    pub deadline_expired: bool,
    /// The host was already missing on the last look: the wrapper may write its exit just after
    /// it ended.
    pub missing_before: bool,
    /// What the watchers found (`onPoll`): a limit, a retry loop or idleness.
    pub watched: Option<End>,
}

/// `None` while the run goes on.
pub fn decide(kind: Kind, state: &RunState, look: Look, now: f64) -> Option<End> {
    let conversation = kind == Kind::Conversation;
    let reported = match clock::status(state) {
        Some("done") => Some(true),
        Some("failed") => Some(false),
        _ => None,
    };
    if !look.held
        && !conversation
        && let Some(done) = reported
    {
        return Some(if look.stop_requested {
            End::Stopped
        } else {
            End::Reported(done)
        });
    }
    if let Some(code) = state.exit {
        if look.stop_requested {
            return Some(End::Stopped);
        }
        // A reporting run that exits without its report did not finish.
        return Some(End::Exited(if conversation || code != 0 {
            code
        } else {
            1
        }));
    }
    if !state.alive && look.missing_before {
        return Some(End::Lost);
    }
    if look.stop_requested {
        return Some(End::Stopped);
    }
    if look.held || conversation {
        return None;
    }
    if look.deadline_expired {
        return Some(End::Timeout);
    }
    match look.watched {
        // A limit or a retry loop never clears inside the session, even one that looks idle.
        Some(end @ (End::Limit | End::Provider)) => Some(end),
        Some(end) if clock::waiting_since(state, now).is_none() => Some(end),
        _ => None,
    }
}

const REPORT_CHARS: usize = 4000;

fn tail(text: &str, max: usize) -> &str {
    let mut at = text.len().saturating_sub(max);
    while !text.is_char_boundary(at) {
        at += 1;
    }
    &text[at..]
}

fn transcript(dir: &Path) -> String {
    let bytes = std::fs::read(dir.join("transcript-report.md")).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    tail(&text, 16_000).trim().to_owned()
}

/// The attempt's report. `detail` is the limit or provider text the watchers found.
pub fn report(kind: Kind, dir: &Path, end: End, detail: &str) -> String {
    let signal = reports::read_report(dir).map(|r| r.summary);
    let transcript = transcript(dir);
    if kind == Kind::Conversation {
        if !transcript.is_empty() {
            return transcript;
        }
        return signal.unwrap_or_else(|| {
            if matches!(end, End::Exited(_)) {
                "Agent session ended".into()
            } else {
                "Session stopped".into()
            }
        });
    }
    let without = |what: &str| {
        let said = signal
            .as_ref()
            .map(|s| format!("\n\n{s}"))
            .unwrap_or_default();
        format!("Interactive session {what} without an explicit completion report{said}")
    };
    let head = match end {
        End::Reported(_) => signal.clone().unwrap_or_default(),
        End::Limit => format!("Usage limit reached:\n{detail}"),
        End::Provider => format!("Provider kept retrying: {detail}"),
        End::Exited(_) => without("exited"),
        End::Timeout => without("timeout"),
        End::Stopped => without("stopped"),
        End::Idle => without("idle"),
        End::Lost => without("lost"),
    };
    if transcript.is_empty() {
        head
    } else {
        format!("{head}\n\n{}", tail(&transcript, REPORT_CHARS))
    }
}

/// `conversationActivity`.
pub fn activity(state: &RunState) -> &'static str {
    if state.exit.is_some() || !state.alive {
        return "ended";
    }
    match clock::status(state) {
        Some("needs-input") => "waiting",
        Some("turn-ended" | "done" | "failed") => "idle",
        Some("running") => "working",
        _ if state.last_output_at.is_none() => "starting",
        _ => "working",
    }
}

#[cfg(test)]
mod tests;
