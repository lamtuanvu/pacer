#![allow(clippy::unwrap_used)]
use super::*;
use std::{collections::HashMap, os::unix::fs::PermissionsExt, path::Path};

/// Every spelling of "skip the permission prompt, trust the folder or lift the sandbox" any
/// supported agent has had (blocker B9).
const FORBIDDEN: &[&str] = &[
    "--dangerously-skip-permissions",
    "--dangerously-bypass-approvals-and-sandbox",
    "--allow-dangerously-skip-permissions",
    "--yolo",
    "--auto",
    "--always-approve",
    "--force",
    "-f",
    "--trust",
    "--sandbox",
    "--full-auto",
    "--bypass",
    "--approval-mode",
    "--ask-for-approval",
    "--permission-mode",
    "--no-sandbox",
];

fn assert_normal_prompt(agent: &str, argv: &[String], prompt: &str) {
    for word in argv {
        let lower = word.to_ascii_lowercase();
        // The prompt is free text; only the words around it are flags.
        if word == prompt {
            continue;
        }
        assert!(
            !FORBIDDEN.contains(&lower.as_str())
                && !lower.contains("dangerously")
                && !lower.contains("yolo")
                && !lower.contains("bypass"),
            "{agent} argv carries a permission-skipping flag: {argv:?}"
        );
    }
    assert!(argv.iter().any(|w| w == prompt), "{agent}: {argv:?}");
}

fn ctx(dir: &Path, bin: &Path) -> Ctx {
    Ctx::with(
        dir.to_path_buf(),
        dir.join(".pacer"),
        HashMap::from([(
            "PATH".to_owned(),
            format!("{}:/usr/bin:/bin", bin.display()),
        )]),
        1000.0,
    )
}

#[test]
fn no_planner_is_launched_with_a_permission_skipping_flag() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // A stub Cursor CLI that identifies itself; nothing real is ever resolved.
    let stub = bin.join("cursor-agent");
    std::fs::write(&stub, "#!/bin/sh\necho 2026.01.02-abcdef1\n").unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ctx = ctx(dir.path(), &bin);
    let prompt = "# Build a pacer strategy\nPlan something.";
    for agent in PLANNERS {
        let argv = planner_argv(&ctx, agent, prompt, "/p/file.md").unwrap();
        assert_normal_prompt(agent, &argv, prompt);
    }
    assert_eq!(
        planner_argv(&ctx, "claude-code", prompt, "f").unwrap(),
        ["claude", "--", prompt]
    );
    assert_eq!(
        planner_argv(&ctx, "codex", prompt, "f").unwrap(),
        ["codex", "--no-daemon", "--", prompt]
    );
    assert_eq!(
        planner_argv(&ctx, "opencode", prompt, "f").unwrap(),
        ["opencode", "--standalone", "--prompt", prompt]
    );
}

#[test]
fn grok_reads_its_prompt_file_and_carries_no_approval_flag() {
    let argv = cursor_family_argv("/bin/grok", Some("grok"), "brief", "/p/a \"b\".md");
    assert_eq!(
        argv,
        [
            "/bin/grok",
            "--",
            "Read the complete task instructions in \"/p/a \\\"b\\\".md\" and carry them out."
        ]
    );
    assert_normal_prompt("grok", &argv, &argv[2]);
    assert_eq!(
        cursor_family_argv("/bin/cursor-agent", Some("cursor"), "brief", "f"),
        ["/bin/cursor-agent", "--", "brief"]
    );
}

#[test]
fn an_unverified_cursor_cli_is_refused_with_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), dir.path());
    let error = planner_argv(&ctx, "cursor", "p", "f").unwrap_err();
    assert_eq!(error.code, Code::InvalidInput);
    assert!(error.message.contains("not found"), "{}", error.message);
}

#[tokio::test]
async fn a_request_names_a_known_planner_and_a_safe_id() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path(), dir.path());
    for bad in [
        serde_json::json!({"agent": "grok", "id": "a"}),
        serde_json::json!({"agent": "codex", "id": "../x"}),
        serde_json::json!({"agent": "codex", "id": "a", "requestId": "a b"}),
        serde_json::json!({"agent": "codex", "id": "a", "worktree": 3}),
    ] {
        let error = open_planner_terminal(&ctx, &bad).await.unwrap_err();
        assert_eq!(error.code, Code::InvalidInput, "{bad}");
    }
    // A missing prompt file is an internal error, not a launch.
    let error = open_planner_terminal(&ctx, &serde_json::json!({"agent": "codex", "id": "none"}))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::Internal);
}
