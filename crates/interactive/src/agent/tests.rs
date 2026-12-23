#![allow(clippy::unwrap_used)]
use super::*;
use std::os::unix::fs::PermissionsExt;

fn stub(dir: &Path, body: &str) -> String {
    let file = dir.join("stub");
    std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    file.display().to_string()
}

fn program<'a>(agent: &'a str, path: &'a str) -> Program<'a> {
    Program {
        agent,
        path,
        model: Some("v/m"),
    }
}

#[test]
fn a_cli_without_the_options_is_refused_and_its_output_is_not_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let path = stub(
        dir.path(),
        "echo 'secret-account --session-id --resume, --add-dir=<d> --model-provider --settings'",
    );
    let error = probe(
        &program("claude-code", &path),
        false,
        dir.path(),
        &Env::new(),
    )
    .unwrap_err();
    assert!(
        error.contains("missing interactive CLI options: --model."),
        "{error}"
    );
    assert!(!error.contains("secret-account"));
    let path = stub(dir.path(), "echo secret-account; exit 3");
    let error = probe(
        &program("claude-code", &path),
        false,
        dir.path(),
        &Env::new(),
    )
    .unwrap_err();
    assert!(error.contains("--version probe failed"), "{error}");
    assert!(!error.contains("secret-account"));
    assert!(probe(&program("grok", &path), false, dir.path(), &Env::new()).is_err());
}

#[test]
fn opencode_creates_its_session_and_recovers_only_the_same_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = stub(dir.path(), "echo '{\"data\":{\"id\":\"ses_1\"}}'");
    let p = program("opencode", &path);
    let env = Env::new();
    assert_eq!(
        identity(&p, None, "t-1", dir.path(), &env),
        Ok(Session::New(Some("ses_1".into())))
    );
    assert_eq!(
        identity(&p, Some("ses_1"), "t-1", dir.path(), &env),
        Ok(Session::Resume("ses_1".into()))
    );
    assert!(identity(&p, Some("ses_2"), "t-1", dir.path(), &env).is_err());
    let claude = program("claude-code", &path);
    let Ok(Session::New(Some(id))) = identity(&claude, None, "t-1", dir.path(), &env) else {
        panic!("claude takes an assigned id");
    };
    assert_eq!(id.len(), 36);
}

#[test]
fn an_old_codex_cannot_run_a_reporting_session() {
    let dir = tempfile::tempdir().unwrap();
    for (out, ok) in [
        ("codex-cli 0.162.1", true),
        ("codex-cli 1.0.0 (x)", true),
        ("codex-cli 0.162.0", false),
        ("codex", false),
    ] {
        let path = stub(dir.path(), &format!("echo '{out}'"));
        let got = require_codex_hooks(&path, dir.path(), &Env::new());
        assert_eq!(got.is_ok(), ok, "{out}: {got:?}");
    }
}
