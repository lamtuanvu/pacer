//! The digest a turn sends with the question (`src/assistant/digest.ts`): the host's own summary of the turn's
//! context, built through the same read pipeline as the tools (permitted operation, projection, redaction, size
//! cap), so it can never carry a key or free text the tools would drop. A read that fails leaves that part out; the
//! digest never fails the turn.
use super::redact::Redactor;
use super::tools::{ReadOps, Scope, escape_markup, run_read_tool};
use pacer_foundation::Ctx;
use pacer_read_model::js::{slice, stringify};
use serde_json::{Value, json};
use std::time::Duration;

/// At most about 2,000 tokens of host-built summary, so most questions need no tool round.
pub const DIGEST_MAX_CHARS: usize = 8_000;
/// One mention keeps at most 2 KiB; the mentions together at most this many bytes.
pub const MENTION_MAX_BYTES: usize = 2048;
pub const MENTIONS_TOTAL_BYTES: usize = 6000;
/// A mention not read by then is left out; reading one never holds the turn longer. The spec's 2 s (S6.A3);
/// TypeScript waits 3 s (`MENTION_TIMEOUT`), a RUST-7 deviation.
pub const MENTION_TIMEOUT: Duration = Duration::from_millis(2000);
/// `<data mention="executor">\n` and `\n</data>` plus the newline before each block.
const BLOCK_TAGS: usize = 36;
/// A repository path can be 4,096 characters; the scope line names it by its first characters.
const SCOPE_NAME_MAX: usize = 200;

/// One mention of the question (`mentionsSchema`).
#[derive(Clone, Debug, PartialEq)]
pub enum Mention {
    Task(String),
    Executor(String),
    Repo(String),
}

impl Mention {
    /// The validated `mentions` of `assistant.ask`; anything else is skipped.
    pub fn from_value(value: &Value) -> Option<Self> {
        let text = |key| value.get(key).and_then(Value::as_str).map(str::to_owned);
        match value.get("kind").and_then(Value::as_str)? {
            "task" => text("id").map(Self::Task),
            "executor" => text("id").map(Self::Executor),
            "repo" => text("repo").map(Self::Repo),
            _ => None,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Task(_) => "task",
            Self::Executor(_) => "executor",
            Self::Repo(_) => "repo",
        }
    }
}

/// UTF-16 length, as JavaScript's `.length`.
fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `clip`: at most `max` UTF-16 units, the last one an ellipsis when cut.
fn clip(text: &str, max: usize) -> String {
    if units(text) > max {
        format!("{}…", slice(text, max.saturating_sub(1)))
    } else {
        text.to_owned()
    }
}

/// `cutBytes`: at most `max` bytes of UTF-8, between characters and never inside a `\uXXXX` escape.
pub fn cut_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = text[..end].trim_end_matches('\u{fffd}');
    // A trailing `\` or `\u` with up to three hex digits is the start of an escape the cut broke.
    let bytes = cut.as_bytes();
    let mut keep = cut.len();
    let hex = bytes
        .iter()
        .rev()
        .take_while(|b| b.is_ascii_hexdigit())
        .count()
        .min(3);
    for digits in (0..=hex).rev() {
        let at = cut.len() - digits;
        if at >= 2 && &bytes[at - 2..at] == b"\\u" {
            keep = at - 2;
            break;
        }
    }
    if keep == cut.len() && cut.ends_with('\\') {
        keep -= 1;
    }
    cut[..keep].to_owned()
}

fn js_number(n: f64) -> String {
    stringify(&pacer_read_model::js::number(n))
}

fn scope_line(scope: &Scope) -> String {
    let named = |text: &str| clip(text, SCOPE_NAME_MAX);
    match scope {
        Scope::Dispatch { days } => format!("Scope: dispatch, last {} days.", js_number(*days)),
        Scope::Task { id } => format!("Scope: task {}.", named(id)),
        Scope::Repo { repo } => format!("Scope: repository {}.", named(repo)),
    }
}

/// `String(value)` for a JSON value that is a number or a string.
fn plain(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => stringify(other),
    }
}

/// `budgetLine`: the chosen account's row of the `budget` tool, in plain words. Never a live reading.
fn budget_line(content: &str, account: Option<&str>) -> String {
    let Ok(view) = serde_json::from_str::<Value>(content) else {
        return "not readable.".into();
    };
    let row = account.and_then(|account| {
        view["accounts"]
            .as_array()?
            .iter()
            .find(|a| a["name"].as_str() == Some(account))
    });
    let Some(row) = row else {
        return format!(
            "{} has no cached reading.",
            account.unwrap_or("The chosen account")
        );
    };
    let account = account.unwrap_or_default();
    let truthy = |key: &str| row.get(key).is_some_and(pacer_read_model::js::truth);
    let mut facts = Vec::new();
    if truthy("verdict") {
        facts.push(format!("verdict {}", plain(&row["verdict"])));
    }
    for (key, word) in [("usedPct", "used"), ("pacePct", "pace")] {
        if let Some(n) = row.get(key).and_then(Value::as_f64) {
            facts.push(format!("{word} {}%", js_number(n)));
        }
    }
    if truthy("window") {
        facts.push(format!("window {}", plain(&row["window"])));
    }
    if row.get("resetsAt").is_some_and(|v| !v.is_null()) {
        facts.push(format!("resets {}", plain(&row["resetsAt"])));
    }
    if truthy("stale") {
        facts.push("stale".into());
    }
    if facts.is_empty() {
        format!("{account}: no cached reading.")
    } else {
        format!("{account}: {}.", facts.join(", "))
    }
}

/// What the digest reads with.
pub struct DigestInput<'a> {
    pub reads: &'a dyn ReadOps,
    pub scope: &'a Scope,
    pub redactor: &'a Redactor,
    pub account: Option<&'a str>,
    pub mentions: &'a [Mention],
    /// The repositories a mention may name (keys and paths).
    pub known_repos: &'a [String],
    pub timeout: Duration,
}

/// `knownRepos`: the registered repositories a mention may name, by key and by path.
pub fn known_repos(ctx: &Ctx) -> Vec<String> {
    pacer_repos::list_repos_read_only(&ctx.pacer_home)
        .into_iter()
        .flat_map(|r| [r.key, r.path])
        .collect()
}

/// `^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$`.
fn safe_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

/// The data of one mention, as JSON text, or none when it cannot be read in this scope. Everything goes through
/// the assistant's own read tools.
async fn mention_body(ctx: &Ctx, m: &Mention, o: &DigestInput<'_>) -> Option<String> {
    let run = |tool: &'static str, args: Value| async move {
        let out = run_read_tool(ctx, tool, &args, o.reads, o.scope, o.redactor).await;
        if !out.ok {
            return None;
        }
        let view: Value = serde_json::from_str(&out.content).ok()?;
        (!view.get("empty").is_some_and(pacer_read_model::js::truth)).then_some(view)
    };
    match m {
        Mention::Task(id) => {
            if !safe_id(id) {
                return None;
            }
            let view = run("task_get", json!({"id": id})).await?;
            let node = view["nodes"]
                .as_array()
                .and_then(|nodes| {
                    nodes
                        .iter()
                        .find(|n| n["taskId"].as_str() == Some(id) || n["id"].as_str() == Some(id))
                })
                .unwrap_or(&view);
            let (title, state) = (node.get("title"), node.get("state"));
            if title.is_none() && state.is_none() {
                return None;
            }
            // Only these fields: the title and state the tools already show, never the goal, context or decisions.
            let mut out = serde_json::Map::new();
            out.insert("id".into(), json!(id));
            for (key, value) in [
                ("title", title),
                ("state", state),
                ("executor", node.get("executor")),
            ] {
                if let Some(value) = value {
                    out.insert(key.into(), value.clone());
                }
            }
            Some(stringify(&Value::Object(out)))
        }
        Mention::Executor(id) => {
            let view = run("budget", json!({})).await?;
            let known = view["accounts"]
                .as_array()
                .is_some_and(|a| a.iter().any(|a| a["name"].as_str() == Some(id)));
            known.then(|| {
                stringify(&json!({"id": id, "usage": budget_line(&stringify(&view), Some(id))}))
            })
        }
        Mention::Repo(repo) => {
            // A repository must be a registered one, and inside a repository scope only that one.
            let in_scope = match o.scope {
                Scope::Repo { repo: scoped } if scoped != repo => return None,
                Scope::Repo { .. } => true,
                _ => false,
            };
            if !in_scope && !o.known_repos.iter().any(|known| known == repo) {
                return None;
            }
            let view = run("tasks_list", json!({"repo": repo, "limit": 20})).await?;
            Some(format!(
                "{{\"repo\":{},\"work\":{}}}",
                stringify(&json!(repo)),
                stringify(&view)
            ))
        }
    }
}

async fn mention_block(ctx: &Ctx, m: &Mention, o: &DigestInput<'_>, cap: usize) -> String {
    let body = tokio::time::timeout(o.timeout, mention_body(ctx, m, o))
        .await
        .ok()
        .flatten();
    let text = body.unwrap_or_else(|| match m {
        Mention::Repo(repo) => {
            stringify(&json!({"kind": "repo", "repo": repo, "error": "could not be read"}))
        }
        Mention::Task(id) | Mention::Executor(id) => {
            stringify(&json!({"kind": m.kind(), "id": id, "error": "could not be read"}))
        }
    });
    // Redact first, then escape `<` so the data cannot close its block, then cut.
    format!(
        "<data mention=\"{}\">\n{}\n</data>",
        m.kind(),
        cut_bytes(&escape_markup(&o.redactor.text(&text)), cap)
    )
}

/// `buildDigest`: the scope line, the mentioned items (which keep their room) and the snapshot and budget lines,
/// within [`DIGEST_MAX_CHARS`].
pub async fn build_digest(ctx: &Ctx, o: &DigestInput<'_>) -> String {
    let mut head = vec![scope_line(o.scope)];
    if !o.mentions.is_empty() {
        let n = o.mentions.len();
        let room = MENTIONS_TOTAL_BYTES.min(
            DIGEST_MAX_CHARS
                .saturating_sub(units(&head[0]) + "\nMentioned:".len() + n * BLOCK_TAGS),
        );
        let cap = MENTION_MAX_BYTES.min(room / n);
        let blocks = futures_join(ctx, o, cap).await;
        head.push("Mentioned:".into());
        head.extend(blocks);
    }
    let mut parts = Vec::new();
    for (label, tool) in [("Snapshot", "snapshot"), ("Budget", "budget")] {
        let out = run_read_tool(ctx, tool, &json!({}), o.reads, o.scope, o.redactor).await;
        parts.push(if !out.ok {
            format!("{label}: unavailable.")
        } else if label == "Budget" {
            format!("Budget: {}", budget_line(&out.content, o.account))
        } else {
            format!("{label}: {}", out.content)
        });
    }
    let head = head.join("\n");
    let left = DIGEST_MAX_CHARS.saturating_sub(units(&head) + 1);
    if left == 0 {
        return head;
    }
    format!("{head}\n{}", clip(&parts.join("\n"), left))
}

/// Every mention read side by side, each with its own deadline.
async fn futures_join(ctx: &Ctx, o: &DigestInput<'_>, cap: usize) -> Vec<String> {
    type Block<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send + 'a>>;
    let mut pending: Vec<Block<'_>> = o
        .mentions
        .iter()
        .map(|m| Box::pin(mention_block(ctx, m, o, cap)) as Block<'_>)
        .collect();
    let mut results: Vec<Option<String>> = vec![None; pending.len()];
    std::future::poll_fn(|cx| {
        let mut done = true;
        for (slot, future) in results.iter_mut().zip(pending.iter_mut()) {
            if slot.is_none() {
                match future.as_mut().poll(cx) {
                    std::task::Poll::Ready(block) => *slot = Some(block),
                    std::task::Poll::Pending => done = false,
                }
            }
        }
        if done {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    results.into_iter().flatten().collect()
}

/// `mentionedBlocks`: the digest's `Mentioned:` blocks alone, or "". A CLI that resumes a session may keep the
/// system text it first saw, so a resumed turn also sends these in its user message.
pub fn mentioned_blocks(digest: &str) -> String {
    let Ok(re) =
        regex::Regex::new(r#"(?m)^Mentioned:\n(?:<data mention="[a-z]+">\n(?s:.*?)\n</data>\n?)+"#)
    else {
        return String::new();
    };
    re.find(digest)
        .map(|m| m.as_str().trim_end().to_owned())
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "digest_tests.rs"]
mod tests;
