#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use pacer_foundation::api::{Code, CoreError, OpFuture};
use std::collections::HashMap;

const KEY: &str = "sk-test-endpoint-0123456789";

/// Fixed answers; `task.get` of `t-slow` never answers.
struct Reads(HashMap<&'static str, Value>);

impl ReadOps for Reads {
    fn read<'a>(&'a self, _: &'a Ctx, op: &'a str, params: Value) -> OpFuture<'a> {
        let slow = params["id"].as_str() == Some("t-slow");
        let answer = self
            .0
            .get(op)
            .cloned()
            .ok_or_else(|| CoreError::new(Code::Unavailable, "down"));
        Box::pin(async move {
            if slow {
                std::future::pending::<()>().await;
            }
            answer
        })
    }
}

fn reads() -> Reads {
    Reads(HashMap::from([
        (
            "assistant.budget",
            json!({"mode": "normal", "accounts": [{"name": "claude", "verdict": "ok", "usedPct": 41.5, "pacePct": 30, "window": "5h", "resetsAt": null, "stale": false}]}),
        ),
        (
            "task.get",
            json!({"id": "t-1", "title": format!("fix {KEY}"), "state": "running", "goal": "never shown"}),
        ),
        ("task.list", json!({"tasks": []})),
        ("dispatch.list", json!({"tasks": []})),
    ]))
}

fn ctx() -> Ctx {
    Ctx::with(
        "/home/person".into(),
        "/nonexistent".into(),
        HashMap::new(),
        1.0,
    )
}

async fn digest(mentions: &[Mention], scope: &Scope) -> String {
    let redactor = Redactor::new(vec![KEY.into()], "/home/person".into());
    let reads = reads();
    let known = vec!["/r/known".to_owned()];
    build_digest(
        &ctx(),
        &DigestInput {
            reads: &reads,
            scope,
            redactor: &redactor,
            account: Some("claude"),
            mentions,
            known_repos: &known,
            timeout: Duration::from_millis(50),
        },
    )
    .await
}

#[tokio::test]
async fn the_digest_names_the_scope_and_the_cached_budget() {
    let text = digest(&[], &Scope::Dispatch { days: 7.0 }).await;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Scope: dispatch, last 7 days.");
    // No snapshot probe: that part is left out, the digest never fails.
    assert_eq!(lines[1], "Snapshot: unavailable.");
    assert_eq!(
        lines[2],
        "Budget: claude: verdict ok, used 41.5%, pace 30%, window 5h."
    );
}

#[tokio::test]
async fn mentions_are_redacted_bounded_and_a_slow_or_unknown_one_is_left_out() {
    let mentions = [
        Mention::Task("t-1".into()),
        Mention::Task("t-slow".into()),
        Mention::Task("../etc/passwd".into()),
        Mention::Repo("/r/unknown".into()),
        Mention::Executor("claude".into()),
    ];
    let text = digest(&mentions, &Scope::Dispatch { days: 7.0 }).await;
    assert!(
        !text.contains(KEY) && !text.contains("never shown"),
        "{text}"
    );
    assert!(
        text.contains(r#"{"id":"t-1","title":"fix [redacted]","state":"running"}"#),
        "{text}"
    );
    assert!(
        text.contains(r#"{"kind":"task","id":"t-slow","error":"could not be read"}"#),
        "{text}"
    );
    assert!(
        text.contains(r#"{"kind":"task","id":"../etc/passwd","error":"could not be read"}"#),
        "{text}"
    );
    assert!(
        text.contains(r#"{"kind":"repo","repo":"/r/unknown","error":"could not be read"}"#),
        "{text}"
    );
    assert!(
        text.contains(r#""id":"claude","usage":"claude: verdict ok"#),
        "{text}"
    );
    assert!(text.encode_utf16().count() <= DIGEST_MAX_CHARS);
    let blocks = mentioned_blocks(&text);
    assert!(
        blocks.starts_with("Mentioned:\n<data mention=\"task\">"),
        "{blocks}"
    );
    assert_eq!(blocks.matches("</data>").count(), 5);
}

#[tokio::test]
async fn a_repository_scope_admits_only_its_own_repository() {
    let scope = Scope::Repo {
        repo: "/r/known".into(),
    };
    let text = digest(&[Mention::Repo("/r/other".into())], &scope).await;
    assert!(
        text.contains(r#""repo":"/r/other","error":"could not be read""#),
        "{text}"
    );
}

#[test]
fn cut_bytes_keeps_a_character_boundary() {
    let cut = cut_bytes(&"é".repeat(10), 5);
    assert!(cut.len() <= 5 && cut.is_char_boundary(cut.len()));
}
