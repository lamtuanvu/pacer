//! The runner check for Codex (E15) and the final-text question heuristic
//! (R41) used when the app-server refuses `experimentalApi`.
//!
//! An "uncertain" harness still runs; the check only says what pacer could
//! not confirm, with the version.

/// The versions the TypeScript recordings were made with
/// (`codex-turn.ts`, `test/fixtures/assistant-context/codex.json`).
pub const TESTED_MIN: &str = "0.167.2";
pub const TESTED_MAX: &str = "0.173.0";

/// What the runner check says when questions can only come from the final
/// text.
pub const FINAL_TEXT_ONLY: &str = "questions: final-text only";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessCheck {
    Supported {
        version: String,
    },
    Uncertain {
        version: Option<String>,
        reason: String,
    },
}

fn parse(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.split(['-', '+', ' ']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let triple = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(triple)
}

/// Check a Codex `version` (from the `initialize` response's `userAgent`)
/// and whether it accepted `experimentalApi` (`None`: not known yet).
pub fn harness_check(version: Option<&str>, experimental: Option<bool>) -> HarnessCheck {
    let uncertain = |reason: String| HarnessCheck::Uncertain {
        version: version.map(str::to_string),
        reason,
    };
    if experimental == Some(false) {
        return uncertain(format!(
            "codex app-server refused experimentalApi; {FINAL_TEXT_ONLY}"
        ));
    }
    let Some(v) = version else {
        return uncertain("codex did not report its version".into());
    };
    let (Some(have), Some(min), Some(max)) = (parse(v), parse(TESTED_MIN), parse(TESTED_MAX))
    else {
        return uncertain(format!("codex version {v} is not a version pacer can read"));
    };
    if have < min || have > max {
        return uncertain(format!(
            "codex {v} is outside the tested range {TESTED_MIN}..={TESTED_MAX}"
        ));
    }
    if experimental != Some(true) {
        return uncertain(format!("codex {v} has not answered initialize yet"));
    }
    HarnessCheck::Supported {
        version: v.to_string(),
    }
}

/// The longest question the heuristic returns.
const QUESTION_MAX: usize = 2_000;

/// The final-text heuristic (R41): the question a turn's final text ends
/// with, if its last non-empty line (markdown emphasis and quotes trimmed)
/// ends with `?`. The runner treats it as a question only when the turn also
/// made no edits.
pub fn final_text_question(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    let bare = line.trim_end_matches(['*', '_', '`', '"', '\'', ')', ' ']);
    if !bare.ends_with('?') {
        return None;
    }
    let bare = bare.trim_start_matches(['*', '_', '`', '>', '-', ' ']);
    Some(match bare.char_indices().nth(QUESTION_MAX) {
        Some((at, _)) => bare[..at].to_string(),
        None => bare.to_string(),
    })
}
