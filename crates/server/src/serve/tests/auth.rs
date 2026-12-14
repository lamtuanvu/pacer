#![allow(clippy::unwrap_used)]
use super::*;
use axum::http::{Method, Request};
use std::collections::HashMap;

#[test]
fn ensure_token_repairs_the_mode_of_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("ph");
    std::fs::create_dir_all(&home).unwrap();
    let path = home.join("token");
    std::fs::write(&path, "abc\n").unwrap();
    std::fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let ctx = Ctx::with(dir.path().to_owned(), home, HashMap::new(), 0.0);
    assert_eq!(ensure_token(&ctx).unwrap(), "abc");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
        0o600
    );
}

#[test]
fn ensure_token_replaces_a_symlinked_token_file() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("ph");
    std::fs::create_dir_all(&home).unwrap();
    let target = dir.path().join("elsewhere");
    std::fs::write(&target, "outside\n").unwrap();
    std::fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    let path = home.join("token");
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let ctx = Ctx::with(dir.path().to_owned(), home, HashMap::new(), 0.0);
    let token = ensure_token(&ctx).unwrap();
    assert_ne!(token, "outside");
    let meta = fs::symlink_metadata(&path).unwrap();
    assert!(meta.is_file() && !meta.file_type().is_symlink());
    assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
    assert_eq!(fs::read_to_string(&target).unwrap(), "outside\n");
    assert_eq!(fs::read_to_string(&path).unwrap().trim(), token);
}

#[test]
fn a_token_file_owned_by_another_user_is_untrusted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    std::fs::write(&path, "abc\n").unwrap();
    let meta = fs::symlink_metadata(&path).unwrap();
    let mine = nix::unistd::geteuid().as_raw();
    assert_eq!(untrusted_token_file(&meta, mine), None);
    assert_eq!(
        untrusted_token_file(&meta, mine.wrapping_add(1)),
        Some("owned by another user")
    );
}

#[test]
fn ensure_token_replaces_a_token_file_that_is_not_a_regular_file() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("ph");
    std::fs::create_dir_all(&home).unwrap();
    let path = home.join("token");
    nix::unistd::mkfifo(&path, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let ctx = Ctx::with(dir.path().to_owned(), home, HashMap::new(), 0.0);
    let token = ensure_token(&ctx).unwrap();
    assert!(fs::symlink_metadata(&path).unwrap().is_file());
    assert_eq!(fs::read_to_string(&path).unwrap().trim(), token);
}

const PORT: u16 = 4317;
const SERVICE_TOKEN: &str = "service-token";
const HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Forwarded to the core with the task-grant header.
    Task,
    Rejected(StatusCode),
    /// Bearer, cookie, health or app-auth: never a scoped credential.
    Unscoped,
}

fn verdict(method: Method, path: &str, bearer: &str) -> Verdict {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{PORT}"))
        .header("authorization", format!("Bearer {bearer}"))
        .body(())
        .unwrap();
    let ctx = Ctx::with(
        "/nonexistent".into(),
        "/nonexistent".into(),
        HashMap::new(),
        1.0,
    );
    match classify(&request, PORT, SERVICE_TOKEN, &ctx) {
        Decision::Forward {
            auth: AuthKind::Task,
        } => Verdict::Task,
        Decision::Forward { .. } | Decision::Health | Decision::AppAuth => Verdict::Unscoped,
        Decision::Reject(response) => Verdict::Rejected(response.status()),
    }
}

const ASSISTANT: &str = "pag_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn assistant_grant_forwards_only_its_one_operation() {
    assert_eq!(
        verdict(Method::POST, "/v3/ops/assistant.tool", ASSISTANT),
        Verdict::Task
    );
    for path in [
        "/v3/ops/assistant.status",
        "/v3/ops/assistant.ask",
        "/v3/ops/task.get",
        "/v3/ops/dispatch.child",
        "/v3/snapshot",
        "/v3/assistant/turns/turn-1/stream",
        "/v2/ops/assistant.tool",
    ] {
        assert_eq!(
            verdict(Method::POST, path, ASSISTANT),
            Verdict::Rejected(StatusCode::FORBIDDEN),
            "{path}"
        );
    }
    assert_eq!(
        verdict(Method::GET, "/v3/ops/assistant.tool", ASSISTANT),
        Verdict::Rejected(StatusCode::FORBIDDEN)
    );
}

#[test]
fn a_malformed_assistant_grant_is_never_a_task_grant() {
    // Wrong length, uppercase hex and a wrong prefix all fall through to the session path.
    for bearer in [
        "pag_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde".to_string(),
        format!("pag_{}", "A".repeat(64)),
        format!("pag_{}", HEX.replace('a', "g")),
        format!("pwag_{HEX}"),
    ] {
        assert_ne!(
            verdict(Method::POST, "/v3/ops/assistant.tool", &bearer),
            Verdict::Task,
            "{bearer}"
        );
    }
}

#[test]
fn work_and_enforcement_grants_keep_their_own_routes() {
    let work = format!("pwg_{HEX}");
    assert_eq!(
        verdict(Method::POST, "/v3/ops/assistant.tool", &work),
        Verdict::Task
    );
    assert_eq!(
        verdict(Method::POST, "/v3/ops/task.get", &work),
        Verdict::Task
    );
    assert_eq!(
        verdict(Method::POST, "/v3/snapshot", &work),
        Verdict::Rejected(StatusCode::FORBIDDEN)
    );
    let enforcement = format!("pet_{HEX}");
    assert_eq!(
        verdict(
            Method::POST,
            "/v3/ops/dispatch.enforcement.denied",
            &enforcement
        ),
        Verdict::Task
    );
    assert_eq!(
        verdict(Method::POST, "/v3/ops/assistant.tool", &enforcement),
        Verdict::Rejected(StatusCode::FORBIDDEN)
    );
}

#[test]
fn a_run_grant_forwards_operation_posts_for_the_core_to_verify() {
    // The core, not the front door, decides which operations and which run the grant covers.
    let run = format!("prg_{HEX}");
    for path in [
        "/v3/ops/run.get",
        "/v3/ops/run.publish",
        "/v3/ops/run.submit_graph",
        "/v3/ops/run.choose",
        "/v3/ops/run.decide",
        "/v3/ops/step.retry",
        "/v3/ops/step.skip",
        "/v3/ops/question.answer",
        "/v3/ops/run.answer",
        "/v3/ops/run.start",
    ] {
        assert_eq!(verdict(Method::POST, path, &run), Verdict::Task, "{path}");
    }
}

#[test]
fn a_run_grant_is_refused_off_the_operation_route() {
    let run = format!("prg_{HEX}");
    for path in [
        "/v3/snapshot",
        "/v3/events",
        "/v3/hello",
        "/v3/session/exchange",
        "/v3/tasks/t-1/log",
        "/v3/tasks/t-1/session",
        "/v2/ops/run.get",
        "/v3/ops",
        "/app/x",
        "/other",
    ] {
        assert_eq!(
            verdict(Method::POST, path, &run),
            Verdict::Rejected(StatusCode::FORBIDDEN),
            "{path}"
        );
    }
    for method in [Method::GET, Method::HEAD, Method::PUT, Method::DELETE] {
        assert_eq!(
            verdict(method.clone(), "/v3/ops/run.get", &run),
            Verdict::Rejected(StatusCode::FORBIDDEN),
            "{method}"
        );
    }
}

#[test]
fn a_malformed_run_grant_is_never_a_task_grant() {
    for bearer in [
        format!("prg_{}", &HEX[1..]),
        format!("prg_{HEX}0"),
        format!("prg_{}", "A".repeat(64)),
        format!("prg_{}", HEX.replace('a', "g")),
        format!("prgx{HEX}"),
    ] {
        assert_eq!(
            verdict(Method::POST, "/v3/ops/run.get", &bearer),
            Verdict::Rejected(StatusCode::UNAUTHORIZED),
            "{bearer}"
        );
    }
}

fn preview(method: Method, path: &str, host: &str) -> Decision {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", host)
        .body(())
        .unwrap();
    let ctx = Ctx::with(
        "/nonexistent".into(),
        "/nonexistent".into(),
        HashMap::new(),
        1.0,
    );
    classify(&request, PORT, SERVICE_TOKEN, &ctx)
}

#[test]
fn a_cookieless_preview_get_forwards_without_credentials() {
    let host = format!("127.0.0.1:{PORT}");
    let path = format!("/canvas-preview/{HEX}/base/a.html");
    for method in [Method::GET, Method::HEAD] {
        assert!(matches!(
            preview(method, &path, &host),
            Decision::Forward {
                auth: AuthKind::Preview
            }
        ));
    }
}

#[test]
fn a_non_loopback_preview_peer_is_rejected_before_token_lookup() {
    let mut request = Request::builder()
        .uri(format!("/canvas-preview/{HEX}/base/a.html"))
        .header("host", format!("127.0.0.1:{PORT}"))
        .body(())
        .unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [192, 0, 2, 1],
            1234,
        ))));
    let ctx = Ctx::with(
        "/nonexistent".into(),
        "/nonexistent".into(),
        HashMap::new(),
        1.0,
    );
    let Decision::Reject(reply) = classify(&request, PORT, SERVICE_TOKEN, &ctx) else {
        panic!("non-loopback peer reached route");
    };
    assert_eq!(reply.status(), StatusCode::MISDIRECTED_REQUEST);
}

#[test]
fn a_preview_with_another_method_is_405() {
    let host = format!("127.0.0.1:{PORT}");
    let path = format!("/canvas-preview/{HEX}/base/a.html");
    for method in [Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS] {
        let Decision::Reject(response) = preview(method.clone(), &path, &host) else {
            panic!("{method} was not rejected");
        };
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
    }
}

#[test]
fn a_preview_with_a_foreign_host_or_encoded_dots_is_refused() {
    let path = format!("/canvas-preview/{HEX}/base/a.html");
    let Decision::Reject(response) = preview(Method::GET, &path, "evil.example") else {
        panic!("foreign host was forwarded");
    };
    assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
    let host = format!("127.0.0.1:{PORT}");
    for path in [
        format!("/canvas-preview/{HEX}/base/%2e%2e/secret.html"),
        format!("/canvas-preview/{HEX}/base/..%2fsecret.html"),
        format!("/canvas-preview/{HEX}/base/../secret.html"),
    ] {
        let Decision::Reject(response) = preview(Method::GET, &path, &host) else {
            panic!("{path} was forwarded");
        };
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[test]
fn the_service_bearer_still_authenticates_every_route() {
    for (method, path) in [
        (Method::POST, "/v3/ops/assistant.tool"),
        (Method::GET, "/v3/snapshot"),
    ] {
        assert_eq!(
            verdict(method, path, SERVICE_TOKEN),
            Verdict::Unscoped,
            "{path}"
        );
    }
}
