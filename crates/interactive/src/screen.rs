//! What an unattended agent's terminal shows when its account cannot go on: `detectSessionLimit`,
//! `retryBanner` (`src/exec/limits.ts`) and `retryLoopVerdict` (`src/exec/direct.ts`). Only an
//! agent's own error lines count, at the start of a line: a working agent can show source, diffs
//! or tests that mention rate limits.
use crate::end::End;
use pacer_foundation::fsutil::write_private;
use pacer_sessions::{recording::read_recording, run::RunState};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::LazyLock,
};

/// A quiet screen is checked for a limit error after this long.
const QUIET_S: f64 = 15.0;
/// Seconds between replays of a recording whose output hints at a retry banner.
const RENDER_S: f64 = 10.0;

fn compile(patterns: &[&str]) -> Vec<Regex> {
    patterns.iter().filter_map(|p| Regex::new(p).ok()).collect()
}

static CURSOR: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    compile(&[
        r"(?i)^\s*Error: .*\busage limit reached\b",
        r"(?i)^\s*rateLimitReason: \w+",
        r"(?i)^\s*ActionRequiredError: .*\busage limit\b",
    ])
});
static BANNER: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    compile(&[r"^\s*⚠\s*Retrying in (\d+)s\s*·\s*attempt (\d+)\s*·\s*(\S.*?)\s*$"])
});
static HINT: LazyLock<Vec<Regex>> =
    LazyLock::new(|| compile(&[r"attempt\s*\d", r"Retry|in\s*\d+s"]));
static ESCAPES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    compile(&[r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-_])"])
});
static SERVER_ERROR: LazyLock<Vec<Regex>> =
    LazyLock::new(|| compile(&[r"(?i)\b(?:HTTP|status)\s*5\d\d\b"]));

/// The screen from the first line of the agent's own limit error (`sessionLimitExcerpt`).
pub fn limit_excerpt(agent: &str, text: &str) -> Option<String> {
    if agent != "cursor" {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|line| CURSOR.iter().any(|re| re.is_match(line)))?;
    let excerpt = lines[at..].join("\n");
    Some(excerpt.trim().chars().take(1000).collect())
}

fn tail(file: &Path, bytes: u64) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(file)?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(bytes)))?;
        let mut out = Vec::new();
        file.take(bytes).read_to_end(&mut out)?;
        Ok(out)
    };
    String::from_utf8_lossy(&read().unwrap_or_default()).into_owned()
}

/// `sessionLimitText`: the recent transcript without the lines that echo the prompt, which can
/// itself discuss limits.
fn recent(dir: &Path) -> String {
    let prompt = std::fs::read_to_string(dir.join("prompt.md")).unwrap_or_default();
    let echoed: Vec<&str> = prompt
        .lines()
        .map(str::trim)
        .filter(|l| l.len() >= 8)
        .collect();
    let text = tail(&dir.join("stdout"), 16 * 1024);
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !echoed.contains(&l.trim()) && !l.contains("prompt.md"))
        .collect();
    lines[lines.len().saturating_sub(60)..].join("\n")
}

/// The limit error an agent left on its screen when it exited.
pub fn exit_limit(agent: &str, dir: &Path) -> Option<String> {
    limit_excerpt(agent, &recent(dir))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Banner {
    limit: bool,
    reason: String,
}

/// The latest provider retry banner; server errors and overload stay transient.
fn banner(screen: &str) -> Option<Banner> {
    let found = screen
        .lines()
        .rev()
        .find_map(|line| BANNER.first()?.captures(line))?;
    let reason = found[3].to_owned();
    let transient = SERVER_ERROR.iter().any(|re| re.is_match(&reason))
        || pacer_exec::limits::detect_transient(&reason);
    Some(Banner {
        limit: !transient && pacer_exec::limits::detect_limit("", 1, false, "", &reason),
        reason,
    })
}

/// The run's current screen as plain text, replayed from its last checkpoint.
fn rendered(dir: &Path) -> String {
    let Ok(recording) = read_recording(dir, None) else {
        return String::new();
    };
    let size = |v: &Value, key: &str, or: u64| v[key].as_u64().unwrap_or(or) as usize;
    let checkpoint = recording.checkpoint.unwrap_or(Value::Null);
    let mut screen = pacer_screen::Screen::new(
        size(&checkpoint, "cols", 120),
        size(&checkpoint, "rows", 36),
    );
    for part in ["scrollbackAnsi", "screenAnsi"] {
        screen.write(checkpoint[part].as_str().unwrap_or_default().as_bytes());
    }
    for frame in &recording.frames {
        match (frame.kind, frame.data.as_slice()) {
            (1, data) => screen.write(data),
            (2, &[a, b, c, d]) => screen.resize(
                u16::from_be_bytes([a, b]).into(),
                u16::from_be_bytes([c, d]).into(),
            ),
            _ => {}
        }
    }
    let text = screen.plain(true);
    let lines: Vec<&str> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(60)..].join("\n")
}

fn stamp(dir: &Path) -> String {
    ["session.log", "session.ckpt"]
        .map(|name| {
            std::fs::metadata(dir.join(name)).map_or_else(
                |_| "-".to_owned(),
                |m| format!("{}:{:?}", m.len(), m.modified().ok()),
            )
        })
        .join("/")
}

/// Watches one unattended run.
#[derive(Default)]
pub struct Watch {
    checked: Option<u64>,
    banner: Option<Banner>,
    stamp: String,
    rendered: String,
    rendered_at: Option<f64>,
    hinted: bool,
}

impl Watch {
    /// A limit, or a transient provider error that outlasted `window` seconds without progress,
    /// with its text. The window is kept in the run directory, so a restart does not reset it.
    pub fn look(
        &mut self,
        agent: &str,
        dir: &Path,
        state: &RunState,
        progressed: bool,
        window: f64,
        now: f64,
    ) -> Option<(End, String)> {
        if self.checked != Some(state.stdout_bytes)
            && now - state.last_output_at.unwrap_or(now) >= QUIET_S
        {
            self.checked = Some(state.stdout_bytes);
            if let Some(text) = limit_excerpt(agent, &recent(dir)) {
                return Some((End::Limit, text));
            }
        }
        if agent != "opencode" {
            return None;
        }
        let stamp = stamp(dir);
        if stamp != self.stamp {
            let raw = tail(&dir.join("session.log"), 64 * 1024);
            let plain = ESCAPES
                .iter()
                .fold(raw, |t, re| re.replace_all(&t, "").into_owned());
            self.hinted = HINT.iter().all(|re| re.is_match(&plain));
            self.stamp.clone_from(&stamp);
        }
        if !self.hinted {
            self.banner = None;
        } else if stamp != self.rendered && self.rendered_at.is_none_or(|at| now - at >= RENDER_S) {
            self.rendered_at = Some(now);
            self.rendered = stamp;
            self.banner = banner(&rendered(dir));
        }
        let file = dir.join("retry-window.json");
        if progressed {
            let _ = std::fs::remove_file(&file);
        }
        let shown = self.banner.as_ref()?;
        if shown.limit {
            return Some((End::Limit, shown.reason.clone()));
        }
        let open = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["since"].as_f64());
        match open {
            Some(since) => (now - since >= window).then(|| (End::Provider, shown.reason.clone())),
            None => {
                let body = json!({"since": now, "reason": shown.reason}).to_string();
                let _ = write_private(&file, body.as_bytes());
                None
            }
        }
    }
}

#[cfg(test)]
mod tests;
