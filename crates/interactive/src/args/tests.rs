#![allow(clippy::unwrap_used)]
use super::*;

fn program(agent: &'static str) -> Program<'static> {
    Program {
        agent,
        path: "/bin/agent",
        model: Some("m1"),
    }
}

fn talk(agent: &'static str, session: Session) -> String {
    conversation(
        &program(agent),
        &session,
        "do it; $(touch x)",
        Path::new("/w"),
        Path::new("/run"),
        true,
    )
    .unwrap()
    .join("|")
}

#[test]
fn a_conversation_starts_or_resumes_each_agent() {
    let new = || Session::New(Some("s1".into()));
    let resume = || Session::Resume("s1".into());
    assert_eq!(
        talk("claude-code", new()),
        "/bin/agent|--add-dir|/run|--model|m1|--session-id|s1|--|do it; $(touch x)"
    );
    assert_eq!(
        talk("claude-code", resume()),
        "/bin/agent|--add-dir|/run|--model|m1|--resume|s1"
    );
    assert_eq!(
        talk("codex", Session::New(None)),
        "/bin/agent|--no-daemon|-C|/w|-s|workspace-write|--add-dir|/run|-m|m1|--|do it; $(touch x)"
    );
    assert_eq!(
        talk("codex", resume()),
        "/bin/agent|resume|--no-daemon|-C|/w|-s|workspace-write|--add-dir|/run|-m|m1|--|s1"
    );
    assert_eq!(
        talk("opencode", new()),
        "/bin/agent|--standalone|--session|s1|--prompt|do it; $(touch x)"
    );
    assert_eq!(
        talk("opencode", resume()),
        "/bin/agent|--standalone|--session|s1"
    );
    // A conversation never turns the agent's own permission prompts off.
    for agent in ["claude-code", "codex", "opencode"] {
        for session in [new(), resume()] {
            let argv = talk(agent, session);
            assert!(
                !argv.contains("dangerously") && !argv.contains("--auto"),
                "{argv}"
            );
        }
    }
    let refused = conversation(
        &program("cursor"),
        &new(),
        "x",
        Path::new("/w"),
        Path::new("/run"),
        true,
    );
    assert_eq!(
        refused.unwrap_err(),
        "Interactive sessions are not implemented for cursor."
    );
}

#[test]
fn a_reporting_run_has_a_launcher_for_every_agent() {
    let dir = tempfile::tempdir().unwrap();
    let go = |agent| {
        reporting(
            &program(agent),
            "go",
            Path::new("/w"),
            Path::new("/main"),
            dir.path(),
        )
        .map(|a| a.join("|"))
    };
    let run = dir.path().display();
    assert_eq!(
        go("claude-code").unwrap(),
        "/bin/agent|--dangerously-skip-permissions|--model|m1|--|go"
    );
    assert_eq!(
        go("codex").unwrap(),
        format!(
            "/bin/agent|--no-daemon|-c|projects={{\"/w\"={{trust_level=\"trusted\"}},\"/main\"={{trust_level=\"trusted\"}}}}|-C|/w|--dangerously-bypass-approvals-and-sandbox|--add-dir|{run}|-m|m1|--|go"
        )
    );
    assert!(
        go("cursor")
            .unwrap()
            .ends_with("--workspace|/w|--model|m1|--|go")
    );
    assert!(go("agy").unwrap().ends_with("--prompt-interactive|go"));
    assert_eq!(
        go("opencode").unwrap(),
        "/bin/agent|--standalone|--auto|--prompt|go"
    );
    assert!(
        go("grok")
            .unwrap()
            .contains("Read the complete task instructions in")
    );
    assert!(go("other").is_err());
}

#[test]
fn a_long_prompt_is_a_private_file_and_not_an_argument() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let long = "x".repeat(PROMPT_BYTES + 1);
    let argv = reporting(
        &program("claude-code"),
        &long,
        Path::new("/w"),
        Path::new("/w"),
        dir.path(),
    )
    .unwrap();
    assert!(!argv.iter().any(|a| a.contains("xxxx")));
    let file = dir.path().join("prompt.md");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), long);
    let mode = std::fs::metadata(file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let long = "y".repeat(REQUEST_BYTES + 1);
    assert!(
        request(dir.path(), &long)
            .unwrap()
            .starts_with("Read the request in")
    );
    assert_eq!(request(dir.path(), "short").unwrap(), "short");
}
