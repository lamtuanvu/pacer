use super::session;
use pacer_foundation::Ctx;
use pacer_store::{TaskStore, messages};
use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Write, os::unix::fs::OpenOptionsExt};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn participant(kind: &str, input: &Value) -> String {
    let clean: String = s(&input["session_id"])
        .encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-') => {
                char::from(byte)
            }
            _ => '-',
        })
        .take(96)
        .collect();
    format!(
        "external:{kind}{}",
        if clean.is_empty() {
            String::new()
        } else {
            format!(":{clean}")
        }
    )
}
fn pending(ctx: &Ctx, me: &str, kind: &str) -> Result<Vec<Value>> {
    let mut store = TaskStore::open(&ctx.pacer_home)?;
    messages::ensure_schema(&mut store)?;
    let mut found = BTreeMap::new();
    let generic = format!("external:{kind}");
    for to in [me, &generic] {
        for m in messages::inbox(&mut store, to, true, None)? {
            found.insert(s(&m["id"]).to_owned(), m);
        }
        let ids: Vec<String> = {
            let db = store.connection()?;
            let mut stmt = db.prepare("SELECT id FROM messages q WHERE recipient=? AND kind='question' AND status='read' AND NOT EXISTS (SELECT 1 FROM messages a WHERE a.reply_to=q.id AND a.kind='answer') ORDER BY id")?;
            stmt.query_map([to], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        for id in ids {
            if let Some(q) = messages::get(&mut store, &id)? {
                let task = messages::task_of(s(&q["from"]))
                    .map(|id| store.read(id))
                    .transpose()?
                    .flatten();
                let asking = task.is_none_or(|t| {
                    let closed = t.get("review").is_some_and(|v| !v.is_null())
                        || t["dismissed"] == true
                        || t["msgClosed"] == true
                        || t["state"] == "stopped";
                    !closed
                        && (!s(&q["requestId"]).starts_with("ask:")
                            || (t["question"].is_object()
                                && t["question"].get("answer").is_none()
                                && t.get("retriedBy").is_none_or(Value::is_null)
                                && t["question"]["text"] == q["body"]
                                && t["question"]["at"] == q["createdAt"]))
                });
                if asking {
                    found.insert(id, q);
                }
            }
        }
    }
    Ok(found.into_values().collect())
}
pub(super) fn render(pending: &[Value]) -> String {
    let mut lines = Vec::new();
    let mut bytes = 0;
    for m in pending.iter().take(20) {
        let excerpt =
            super::quoted_units(&s(&m["body"]).encode_utf16().take(400).collect::<Vec<_>>());
        let line = format!(
            "- {} ({}, {}): {excerpt}",
            super::quoted_units(&s(&m["from"]).encode_utf16().collect::<Vec<_>>()),
            super::quoted_units(&s(&m["kind"]).encode_utf16().collect::<Vec<_>>()),
            super::quoted_units(&s(&m["id"]).encode_utf16().collect::<Vec<_>>())
        );
        if bytes + pacer_js_json::quoted::utf16(&line).len() > 8192 {
            break;
        }
        bytes += pacer_js_json::quoted::utf16(&line).len() + 1;
        lines.push(line);
    }
    if lines.len() < pending.len() {
        lines.push(format!(
            "- … {} more (pacer msg inbox)",
            pending.len() - lines.len()
        ));
    }
    let task = pending
        .iter()
        .find_map(|m| m["taskId"].as_str())
        .unwrap_or("<task>");
    let task = super::quoted_units(&task.encode_utf16().collect::<Vec<_>>());
    format!(
        "{}\nReply with `pacer msg send {task} \"…\"` (or `--answer <id>`); mark read with `pacer msg read <ids>`.",
        lines.join("\n")
    )
}
fn liveness(store: &mut TaskStore) -> Result<&rusqlite::Connection> {
    let db = store.connection()?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS msg_liveness(node TEXT PRIMARY KEY, reason TEXT NOT NULL, since REAL NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, nudges INTEGER NOT NULL DEFAULT 0, next_at REAL NOT NULL, progress_mark TEXT NULL, stalled_at REAL NULL, escalated_at REAL NULL, hook_set TEXT NULL, hook_blocks INTEGER NOT NULL DEFAULT 0);")?;
    let has_nudges = {
        let mut stmt = db.prepare("PRAGMA table_info(msg_liveness)")?;
        stmt.query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .iter()
            .any(|s| s == "nudges")
    };
    if !has_nudges {
        db.execute_batch("ALTER TABLE msg_liveness ADD COLUMN nudges INTEGER NOT NULL DEFAULT 0")?;
    }
    Ok(db)
}
pub(super) fn run(ctx: &Ctx, args: &[String], input: &str) -> Result<String> {
    let [_, _, phase, flag, kind] = args else {
        return Ok(String::new());
    };
    if flag != "--planner"
        || !["claude-code", "codex"].contains(&kind.as_str())
        || !["session", "stop", "prompt"].contains(&phase.as_str())
    {
        return Ok(String::new());
    }
    if !session::applies(ctx, kind, input) {
        return Ok(String::new());
    }
    let raw = super::input(input).unwrap_or(Value::Null);
    let me = participant(kind, &raw);
    if phase == "session" {
        if me != format!("external:{kind}")
            && let Some(file) = ctx.env.get("CLAUDE_ENV_FILE")
        {
            let write = || -> std::io::Result<()> {
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
                    .open(file)?;
                writeln!(
                    f,
                    "export PACER_PLANNER_SESSION='{}'",
                    me.trim_start_matches("external:")
                )
            };
            let _ = write();
        }
        return Ok(session::status_hook(ctx, kind, input));
    }
    let policy = pacer_messaging_ops::policy::effective(
        &mut pacer_messaging_ops::policy::Store::new(&ctx.pacer_home),
        None,
    )?;
    if phase == "stop" && policy["config"]["hooks"]["stop"] != "block" {
        return Ok(String::new());
    }
    let pending = pending(ctx, &me, kind)?;
    if phase == "prompt" {
        if pending.is_empty() {
            return Ok(String::new());
        }
        let text = format!(
            "pacer: you have {} message(s) waiting:\n{}",
            pending.len(),
            render(&pending)
        );
        return Ok(if kind == "claude-code" {
            pacer_js_json::quoted::stringify(
                &json!({"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":text}}),
            )
        } else {
            String::from_utf16_lossy(&pacer_js_json::quoted::utf16(&text))
        });
    }
    let mut store = TaskStore::open(&ctx.pacer_home)?;
    let db = liveness(&mut store)?;
    if pending.is_empty() {
        db.execute(
            "UPDATE msg_liveness SET hook_set=NULL,hook_blocks=0 WHERE node=?",
            [&me],
        )?;
        return Ok(String::new());
    }
    let set = pending
        .iter()
        .map(|m| s(&m["id"]))
        .collect::<Vec<_>>()
        .join("\n");
    let hash: String = Sha256::digest(set.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    tx.execute("INSERT INTO msg_liveness(node,reason,since,next_at,hook_set,hook_blocks) VALUES(?,'',?,?,?,1) ON CONFLICT(node) DO UPDATE SET hook_blocks=CASE WHEN hook_set IS excluded.hook_set THEN hook_blocks+1 ELSE 1 END,hook_set=excluded.hook_set", params![me,ctx.now,ctx.now,hash])?;
    let n: i64 = tx.query_row(
        "SELECT hook_blocks FROM msg_liveness WHERE node=?",
        [&me],
        |r| r.get(0),
    )?;
    tx.commit()?;
    if n > policy["config"]["hooks"]["stop_release_after"]
        .as_i64()
        .unwrap_or(2)
    {
        db.execute("UPDATE msg_liveness SET reason=CASE WHEN reason='' THEN 'unread_external' ELSE reason END, stalled_at=COALESCE(stalled_at,?1),escalated_at=?1 WHERE node=?2 AND escalated_at IS NULL", params![ctx.now,me])?;
        return Ok(String::new());
    }
    Ok(pacer_js_json::quoted::stringify(
        &json!({"decision":"block","reason":format!("pacer: you have {} message(s) waiting before you stop:\n{}", pending.len(), render(&pending))}),
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn session_identity_and_inbox_cap_match_typescript() {
        assert_eq!(
            participant("codex", &json!({"session_id":"a😀b"})),
            "external:codex:a--b"
        );
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            tmp.path().join("home"),
            tmp.path().join("pacer"),
            Default::default(),
            42.0,
        );
        let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
        for _ in 0..201 {
            messages::insert(
                &mut store,
                &messages::NewMessage {
                    task_id: None,
                    root_id: "fixture",
                    from: "human",
                    to: "external:codex",
                    kind: "message",
                    body: "fixture",
                    reply_to: None,
                    request_id: None,
                    held: false,
                },
                ctx.now,
            )
            .unwrap();
        }
        assert_eq!(
            pending(&ctx, "external:codex:session", "codex")
                .unwrap()
                .len(),
            200
        );
    }
}
