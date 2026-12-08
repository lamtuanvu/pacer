//! The stub framework: a fake agent on `PATH`, driven by a scripted JSONL recipe.
//!
//! A recipe is a list of [`Step`]s the `pacer-stub-agent` binary plays back:
//! emit a JSON line on stdout, sleep, wait for a stdin line, write a file, exit.
//! This slice ships the scripted JSONL stub only. The protocol stubs (Claude
//! stream-json, Codex app-server, ACP) arrive with their drivers and implement
//! the same `Recipe` names.
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Write the value as one JSON line on stdout.
    Emit(Value),
    Sleep {
        ms: u64,
    },
    /// Block until one line arrives on stdin.
    WaitLine,
    /// Write `text` to `path` (relative paths resolve against the stub's working directory).
    WriteFile {
        path: String,
        text: String,
    },
    Exit {
        code: i32,
    },
}

/// What a stub agent does when the service runs it.
#[derive(Debug, Clone, PartialEq)]
pub enum Recipe {
    /// Write `out.txt` and end the turn completed.
    Ok,
    /// As `Ok` after `n` seconds.
    Slow(u64),
    /// A rate-limit retry, then an error result "usage limit … resets in 2h".
    Limit,
    /// Exit 127 before any handshake.
    Broken,
    /// A question request; the turn continues after one stdin line.
    Ask(String),
    /// A permission request for a tool.
    Perm(String),
    /// Usage events, then completed.
    Usage,
    /// An unknown request type.
    Drift,
    /// An explicit script.
    Script(Vec<Step>),
}

fn completed() -> Step {
    Step::Emit(json!({"type":"result","status":"completed"}))
}

impl Recipe {
    pub fn steps(&self) -> Vec<Step> {
        let write = || Step::WriteFile {
            path: "out.txt".into(),
            text: "done\n".into(),
        };
        match self {
            Self::Ok => vec![write(), completed(), Step::Exit { code: 0 }],
            Self::Slow(n) => vec![
                Step::Sleep { ms: n * 1000 },
                write(),
                completed(),
                Step::Exit { code: 0 },
            ],
            Self::Limit => vec![
                Step::Emit(json!({"type":"api_retry","category":"rate_limit","delay_ms":1000})),
                Step::Emit(
                    json!({"type":"result","status":"failed","text":"usage limit reached, resets in 2h"}),
                ),
                Step::Exit { code: 1 },
            ],
            Self::Broken => vec![Step::Exit { code: 127 }],
            Self::Ask(question) => vec![
                Step::Emit(json!({"type":"request","id":"q1","kind":"question","text":question})),
                Step::WaitLine,
                write(),
                completed(),
                Step::Exit { code: 0 },
            ],
            Self::Perm(tool) => vec![
                Step::Emit(json!({"type":"request","id":"p1","kind":"permission","tool":tool})),
                Step::WaitLine,
                completed(),
                Step::Exit { code: 0 },
            ],
            Self::Usage => vec![
                Step::Emit(
                    json!({"type":"usage","tokens":{"input":120,"output":40},"cost_usd":0.01}),
                ),
                completed(),
                Step::Exit { code: 0 },
            ],
            Self::Drift => vec![
                Step::Emit(json!({"type":"request","id":"x1","kind":"unheard-of"})),
                Step::WaitLine,
                Step::Exit { code: 0 },
            ],
            Self::Script(steps) => steps.clone(),
        }
    }

    /// The recipe file the stub binary reads.
    pub(crate) fn to_json(&self) -> Value {
        Value::Array(
            self.steps()
                .into_iter()
                .map(|step| match step {
                    Step::Emit(value) => json!({"emit": value}),
                    Step::Sleep { ms } => json!({"sleep_ms": ms}),
                    Step::WaitLine => json!({"wait_line": true}),
                    Step::WriteFile { path, text } => {
                        json!({"write_file": {"path": path, "text": text}})
                    }
                    Step::Exit { code } => json!({"exit": code}),
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_named_recipe_ends_the_process() {
        for recipe in [
            Recipe::Ok,
            Recipe::Slow(1),
            Recipe::Limit,
            Recipe::Broken,
            Recipe::Ask("which?".into()),
            Recipe::Perm("Bash".into()),
            Recipe::Usage,
            Recipe::Drift,
        ] {
            assert!(
                matches!(recipe.steps().last(), Some(Step::Exit { .. })),
                "{recipe:?}"
            );
        }
    }
}
