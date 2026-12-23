#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::HashMap;

fn not_yet(what: &str, owner: &str) -> CoreError {
    CoreError::new(
        Code::Unavailable,
        format!("{what} is not native yet ({owner})"),
    )
}

/// Both steps answer `unavailable`.
struct NotYetSteps;
impl Steps for NotYetSteps {
    fn doctor<'a>(&'a self, _: &'a Ctx) -> Step<'a> {
        Box::pin(async { Err(not_yet("doctor.run", "the doctor port")) })
    }
    fn delegate<'a>(&'a self, _: &'a Ctx, _: Value) -> Step<'a> {
        Box::pin(async { Err(not_yet("task.delegate", "S1.8, S1.9a")) })
    }
}

struct Fake;
impl Steps for Fake {
    fn doctor<'a>(&'a self, _: &'a Ctx) -> Step<'a> {
        Box::pin(async { Err(not_yet("doctor.run", "test")) })
    }
    fn delegate<'a>(&'a self, _: &'a Ctx, params: Value) -> Step<'a> {
        Box::pin(async move {
            assert_eq!(params["kind"], "debug");
            assert!(
                std::path::Path::new(params["repo"].as_str().unwrap())
                    .join("DIAGNOSTICS.md")
                    .exists()
            );
            Ok(json!({"task_id": "t-none"}))
        })
    }
}

fn home(checks: Value, checked_at: f64) -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 5000.0);
    let report = json!({"checkedAt": checked_at, "checks": checks});
    std::fs::create_dir_all(dir.path().join("diagnostics")).unwrap();
    std::fs::write(report_path(&ctx), report.to_string()).unwrap();
    (dir, ctx)
}

fn failing() -> Value {
    json!([{"name": "CLI codex", "level": "fail", "detail": "codex --help exited 1 token=abc", "fix": "reinstall"},
           {"name": "Strategy", "level": "ok", "detail": "fine"}])
}

#[tokio::test]
async fn a_failing_check_becomes_a_task_in_a_scratch_repo() {
    let (_d, ctx) = home(failing(), 4900.0);
    let out = delegate_fix(&ctx, &json!({"check": "CLI codex", "scope": "fix"}), &Fake)
        .await
        .unwrap();
    assert_eq!(out["task"]["task_id"], "t-none");
    assert_eq!(out["check"], "CLI codex");
    let repos: Vec<_> = std::fs::read_dir(scratch_root(&ctx)).unwrap().collect();
    assert_eq!(repos.len(), 1);
    let repo = repos[0].as_ref().unwrap().path();
    assert_eq!(
        std::fs::read_to_string(repo.join(TASK_MARK)).unwrap(),
        "t-none"
    );
    let brief = std::fs::read_to_string(repo.join("DIAGNOSTICS.md")).unwrap();
    assert!(brief.contains("`codex --help`") && brief.contains("reinstall"));
    assert!(!brief.contains("Strategy"), "unrelated checks stay out");
}

#[tokio::test]
async fn refusals_follow_the_typescript_order() {
    let (_d, ctx) = home(failing(), 4900.0);
    let p = |c: &str| json!({"check": c, "scope": "fix"});
    assert_eq!(
        delegate_fix(&ctx, &p("Nope"), &Fake)
            .await
            .unwrap_err()
            .code,
        Code::NotFound
    );
    assert_eq!(
        delegate_fix(&ctx, &p("Strategy"), &Fake)
            .await
            .unwrap_err()
            .code,
        Code::Conflict
    );
    let (_d, ctx) = home(
        json!([{"name": "X", "level": "fail", "detail": "d", "remedy": {"kind": "internal"}}]),
        4900.0,
    );
    assert_eq!(
        delegate_fix(&ctx, &p("X"), &Fake).await.unwrap_err().code,
        Code::NotAllowed
    );
}

#[tokio::test]
async fn a_stale_report_needs_the_doctor_and_an_unready_delegate_cleans_up() {
    let (_d, ctx) = home(failing(), 10.0);
    let error = delegate_fix(
        &ctx,
        &json!({"check": "CLI codex", "scope": "fix"}),
        &NotYetSteps,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, Code::Unavailable);
    assert!(error.message.contains("doctor.run"));
    let (_d, ctx) = home(failing(), 4900.0);
    let error = delegate_fix(
        &ctx,
        &json!({"check": "CLI codex", "scope": "investigate"}),
        &NotYetSteps,
    )
    .await
    .unwrap_err();
    assert!(error.message.contains("task.delegate"));
    assert_eq!(std::fs::read_dir(scratch_root(&ctx)).unwrap().count(), 0);
}

const PEM: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkq\n-----END PRIVATE KEY-----";
const SHAPES: [&str; 8] = [
    "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
    "AKIAABCDEFGHIJKLMNOP",
    "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dBjftJeZ4CVPmB92K27uhbUJU1p1r",
    "passwd=hunter2hunter2",
    "q8Zx3Lm9Tr2Vb7Kp4Wn6Yc1Hd5Jf0GsA",
    "svc-token-value-1234",
    "ep-key-value-98765",
    "Bearer abcdefgh12345678",
];

struct Capture(std::sync::Mutex<Vec<(String, Value)>>);
impl Steps for Capture {
    fn doctor<'a>(&'a self, _: &'a Ctx) -> Step<'a> {
        Box::pin(async { Err(not_yet("doctor.run", "test")) })
    }
    fn delegate<'a>(&'a self, _: &'a Ctx, params: Value) -> Step<'a> {
        Box::pin(async move {
            let file = std::fs::read_to_string(
                std::path::Path::new(params["repo"].as_str().unwrap()).join("DIAGNOSTICS.md"),
            )
            .unwrap();
            self.0.lock().unwrap().push((file, params));
            Ok(json!({"task_id": "t-none"}))
        })
    }
}

#[tokio::test]
async fn secrets_are_redacted_in_the_brief_and_in_the_scratch_file_with_lines_kept() {
    let detail = format!(
        "line one\n{}\nline three {} /home/x",
        SHAPES.join(" | "),
        PEM
    );
    let (dir, mut ctx) = home(
        json!([{"name": "CLI codex", "level": "fail", "detail": detail, "fix": "retry with ghp_abcdefghijklmnopqrstuvwxyz0123456789"}]),
        4900.0,
    );
    std::fs::write(dir.path().join("token"), "svc-token-value-1234\n").unwrap();
    std::fs::write(
        dir.path().join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude:\n    kind: claude\n    usage: quota\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://example.test/v1\n      key: env:EP_KEY\n      models: [{id: m1, context: 1000, output: 100, tools: true}]\nrunners:\n  claude-code: {}\n",
    )
    .unwrap();
    ctx.env.insert("EP_KEY".into(), "ep-key-value-98765".into());
    assert_eq!(configured_secrets(&ctx).len(), 2);
    let steps = Capture(Default::default());
    delegate_fix(&ctx, &json!({"check": "CLI codex", "scope": "fix"}), &steps)
        .await
        .unwrap();
    let seen = steps.0.lock().unwrap();
    let (file, params) = &seen[0];
    for text in [file.as_str(), params["context"].as_str().unwrap()] {
        for secret in SHAPES
            .iter()
            .chain(&["MIIEvQIBADANBgkq", "BEGIN PRIVATE KEY"])
        {
            assert!(!text.contains(secret), "{secret} leaked:\n{text}");
        }
        assert!(
            text.contains("line one") && text.contains("line three"),
            "{text}"
        );
        assert!(text.contains("[redacted]"));
    }
}

#[tokio::test]
async fn an_agents_version_is_read_without_any_key_or_credential_of_pacers() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("claude");
    let script = "#!/bin/sh\n[ -z \"$PACER_KEY_OTHER$PACER_AUTH_TOKEN\" ] || exit 1\n[ \"$OWN_LOGIN\" = kept ] || exit 1\necho 2.0.1\n";
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = [
        ("PATH", dir.path().to_str().unwrap()),
        ("OWN_LOGIN", "kept"),
        ("PACER_KEY_OTHER", "sk-other"),
        ("PACER_AUTH_TOKEN", "bearer"),
    ];
    let env = env.map(|(k, v)| (k.to_owned(), v.to_owned())).into();
    let ctx = Ctx::with(dir.path().into(), dir.path().into(), env, 1.0);
    let (found, version) = agent_facts(&ctx, "claude").await;
    assert_eq!(found, Some(bin));
    assert_eq!(version.as_deref(), Some("2.0.1"));
}
