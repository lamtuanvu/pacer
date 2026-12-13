//! The activity entries the attempt runner writes. Each has the shape `append_activity`
//! accepts (`kind` from its list, `level`, `taskId`); a refused entry is logged, not dropped.
use pacer_foundation::Ctx;
use serde_json::{Value, json};

/// What the runner reports, and the level it reports it at. All use the feed's `message` kind.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Note {
    Stalled,
    AgentWarning,
    SettleFailed,
    RecoveryFailed,
    WrapperStuck,
}

impl Note {
    fn level(self) -> &'static str {
        match self {
            Self::Stalled | Self::AgentWarning => "warn",
            _ => "error",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Stalled => "stalled",
            Self::AgentWarning => "agent_warning",
            Self::SettleFailed => "attempt_settle_failed",
            Self::RecoveryFailed => "attempt_recovery_failed",
            Self::WrapperStuck => "attempt_wrapper_stuck",
        }
    }
}

pub(crate) fn entry(note: Note, task_id: &str, text: &str) -> Value {
    json!({"kind": "message", "level": note.level(), "text": text, "taskId": task_id})
}

pub(crate) fn record(ctx: &Ctx, note: Note, task_id: &str, text: &str) {
    if let Err(error) = pacer_store::append_activity(ctx, entry(note, task_id, text)) {
        eprintln!(
            "pacer: could not record {} for {task_id}: {error}",
            note.label()
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use pacer_store::{ActivityOptions, read_activity};

    #[test]
    fn every_runner_entry_reaches_the_activity_feed() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            dir.path().into(),
            dir.path().into(),
            Default::default(),
            5.0,
        );
        let all = [
            Note::Stalled,
            Note::AgentWarning,
            Note::SettleFailed,
            Note::RecoveryFailed,
            Note::WrapperStuck,
        ];
        for note in all {
            record(&ctx, note, "t-1", &format!("text of {}", note.label()));
        }
        let page = read_activity(&ctx, &ActivityOptions::default()).unwrap();
        assert_eq!(page.entries.len(), all.len(), "{:?}", page.entries);
        for note in all {
            assert!(
                page.entries
                    .iter()
                    .any(|e| e["text"] == format!("text of {}", note.label())
                        && e["taskId"] == "t-1"
                        && e["level"] == note.level()),
                "{note:?}"
            );
        }
    }
}
