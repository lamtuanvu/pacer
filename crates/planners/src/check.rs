//! Planner doctor reads: whether a connect's files are intact, and whether an agent CLI is there
//! (`planner.check` and `planner.detect` of `plugins/pacer-planners`).
use pacer_agent_connect::{fsio::Fs, fsx::sha256_hex, record::PlannerRecord, undo::pieces_present};
use pacer_foundation::api::CoreError;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub struct FileCheck {
    pub path: String,
    pub intact: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckReport {
    pub intact: bool,
    pub files: Vec<FileCheck>,
}

/// Each recorded file: a moved file is intact while its original is gone and its backup is
/// there; any other is intact while it still hashes to what pacer wrote, or while pacer's pieces
/// are still in it. A file the person changed is reported by `intact: false`, never rewritten.
pub fn check(fs: &Fs, record: &PlannerRecord) -> Result<CheckReport, CoreError> {
    let mut files = Vec::new();
    for file in &record.files {
        let image = fs.read(Path::new(&file.path))?;
        let intact = if file.action == "moved" {
            let backup = match &file.backup {
                Some(b) => fs.read(Path::new(b))?.is_some(),
                None => false,
            };
            image.is_none() && backup
        } else {
            image.is_some_and(|i| {
                file.after_hash.as_deref() == Some(sha256_hex(i.text.as_bytes()).as_str())
                    || (!file.undo.is_empty() && pieces_present(&i.text, &file.undo))
            })
        };
        files.push(FileCheck {
            path: file.path.clone(),
            intact,
        });
    }
    Ok(CheckReport {
        intact: files.iter().all(|f| f.intact),
        files,
    })
}

/// The one-line install instruction for an agent.
pub fn install_hint(agent: &str) -> Option<&'static str> {
    Some(match agent {
        "claude-code" => "npm install -g @anthropic-ai/claude-code",
        "codex" => "npm install -g @openai/codex",
        "cursor" => "Install Cursor CLI from https://cursor.com/docs/cli/installation",
        "opencode" => "brew install opencode",
        _ => return None,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub struct Detected {
    pub agent: String,
    pub found: bool,
    pub version: Option<String>,
    pub path: Option<String>,
    pub install_hint: Option<&'static str>,
}

/// The first `\d+\.\d+(?:\.\d+)?` in `text`.
pub fn first_version(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let digits = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count()
    };
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let major = digits(i);
            let dot = i + major;
            if bytes.get(dot) == Some(&b'.') && digits(dot + 1) > 0 {
                let minor = digits(dot + 1);
                let mut end = dot + 1 + minor;
                if bytes.get(end) == Some(&b'.') && digits(end + 1) > 0 {
                    end += 1 + digits(end + 1);
                }
                return Some(text[i..end].to_string());
            }
            i += major;
        } else {
            i += 1;
        }
    }
    None
}

/// Whether the agent's CLI was found and what version it reports. `probe` runs the version
/// command and returns its exit code and output; a probe that fails or exits non-zero leaves the
/// version unknown. Cursor's CLI is never probed.
pub fn detect(
    agent: &str,
    binary: Option<(&str, &str)>,
    probe: &dyn Fn() -> Option<(i32, String, String)>,
) -> Detected {
    let version = binary
        .filter(|(name, _)| *name != "cursor")
        .and_then(|_| probe())
        .filter(|(code, _, _)| *code == 0)
        .and_then(|(_, out, err)| first_version(&format!("{out}\n{err}")));
    Detected {
        agent: agent.to_string(),
        found: binary.is_some(),
        version,
        path: binary.map(|(_, path)| path.to_string()),
        install_hint: install_hint(agent),
    }
}
