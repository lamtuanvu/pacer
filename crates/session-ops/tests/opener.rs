//! Native terminal opener contracts from B5-6.

use pacer_foundation::Ctx;
use pacer_foundation::api::Code;
use pacer_session_ops::opener::{NativeTerminalOpener, OpenTarget, TerminalOpener, TerminalRequest};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::with(
        dir.path().into(),
        dir.path().join(".pacer"),
        HashMap::new(),
        1_800_000_000.0,
    )
}

#[tokio::test]
async fn empty_argv_is_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let request = TerminalRequest {
        argv: vec![],
        env: BTreeMap::new(),
        title: "t".into(),
        target: OpenTarget::Auto,
        worktree: None,
        request_id: None,
    };
    let out = NativeTerminalOpener.open(&ctx(&dir), request).await;
    assert!(out.is_err());
    let err = out.unwrap_err();
    assert_eq!(err.code, Code::InvalidInput);
    assert_eq!(err.message, "terminal command is empty");
}

#[tokio::test]
async fn invalid_env_name_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut env = BTreeMap::new();
    env.insert("1BAD".into(), "x".into());
    let request = TerminalRequest {
        argv: vec!["echo".into(), "hi".into()],
        env,
        title: "t".into(),
        target: OpenTarget::Auto,
        worktree: None,
        request_id: None,
    };
    let out = NativeTerminalOpener.open(&ctx(&dir), request).await;
    assert!(out.is_err());
    let err = out.unwrap_err();
    assert_eq!(err.code, Code::InvalidInput);
    assert_eq!(err.message, "invalid environment variable name");
}

#[tokio::test]
async fn headless_auto_reports_none() {
    let dir = tempfile::tempdir().unwrap();
    let request = TerminalRequest {
        argv: vec!["echo".into(), "hi".into()],
        env: BTreeMap::new(),
        title: "t".into(),
        target: OpenTarget::Auto,
        worktree: None,
        request_id: None,
    };
    let opened = NativeTerminalOpener
        .open(&ctx(&dir), request)
        .await
        .unwrap();
    assert!(!opened.opened);
    assert_eq!(opened.target, "none");
    assert_eq!(opened.command, "echo hi");
    assert!(opened.terminal_id.is_none());
}

#[tokio::test]
async fn builtin_requests_action_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let request = TerminalRequest {
        argv: vec!["echo".into(), "hello".into()],
        env: BTreeMap::new(),
        title: "Action".into(),
        target: OpenTarget::Builtin,
        worktree: Some(PathBuf::from("/tmp")),
        request_id: Some("req-1".into()),
    };
    let opened = NativeTerminalOpener
        .open(&ctx(&dir), request)
        .await
        .unwrap();
    assert!(opened.opened);
    assert_eq!(opened.target, "builtin");
    assert_eq!(opened.command, "echo hello");
    assert!(opened.terminal_id.is_some());
}