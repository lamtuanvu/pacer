#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn claude_gets_a_private_settings_file_with_the_persons_mcp_answers() {
    let dir = tempfile::tempdir().unwrap();
    let mut argv = vec!["claude".to_owned(), "--".into(), "go".into()];
    let mcp = Choices {
        enabled: vec!["a".into()],
        disabled: vec!["b".into()],
    };
    hooks(
        "claude-code",
        Path::new("/bin/it's"),
        dir.path(),
        &mut argv,
        Some(&mcp),
    )
    .unwrap();
    let file = dir.path().join("claude-settings.json");
    assert_eq!(argv[1..3], ["--settings", file.to_str().unwrap()]);
    let settings: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(settings["enabledMcpjsonServers"], json!(["a"]));
    assert_eq!(settings["disabledMcpjsonServers"], json!(["b"]));
    assert!(settings["hooks"]["Notification"].is_array());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600);
    let script = dir.path().join("report-hook.sh");
    assert_eq!(mode(&script), 0o700);
    let text = std::fs::read_to_string(script).unwrap();
    assert!(
        text.contains(r"exec '/bin/it'\''s' _session-hook '"),
        "{text}"
    );
    // Without the answers Claude asks.
    let mut argv = vec!["claude".to_owned()];
    hooks("claude-code", Path::new("/p"), dir.path(), &mut argv, None).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("Mcp"), "{text}");
}

#[test]
fn codex_gets_only_the_events_it_knows_before_its_subcommand() {
    let dir = tempfile::tempdir().unwrap();
    let mut argv = vec!["codex".to_owned(), "resume".into()];
    hooks("codex", Path::new("/p"), dir.path(), &mut argv, None).unwrap();
    assert_eq!(argv[1], "--dangerously-bypass-hook-trust");
    assert_eq!(argv.iter().filter(|a| *a == "-c").count(), 5);
    assert_eq!(argv.last().unwrap(), "resume");
    assert!(!argv.join(" ").contains("PostToolUseFailure"));
    let mut argv = vec!["opencode".to_owned()];
    hooks("opencode", Path::new("/p"), dir.path(), &mut argv, None).unwrap();
    assert_eq!(argv, ["opencode"]);
}

#[test]
fn opencode_reports_through_a_plugin_of_its_own_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut env = Env::from([(CONFIG.to_owned(), r#"{"theme":"x"}"#.to_owned())]);
    opencode_model(&mut env, Some("v/m")).unwrap();
    opencode_plugin(dir.path(), "ses_1", &mut env).unwrap();
    opencode_plugin(dir.path(), "ses_1", &mut env).unwrap();
    let config: Value = serde_json::from_str(&env[CONFIG]).unwrap();
    assert_eq!(config["theme"], "x");
    assert_eq!(config["default_agent"], "build");
    assert_eq!(config["model"], "v/m");
    assert_eq!(config["plugins"].as_array().unwrap().len(), 1);
    let source = std::fs::read_to_string(dir.path().join("report-plugin/index.ts")).unwrap();
    assert!(source.contains("const sessionID = \"ses_1\";"), "{source}");
    assert!(!source.contains("__RUN_DIR__"));
    let mut bad = Env::from([(CONFIG.to_owned(), "[]".to_owned())]);
    assert!(opencode_model(&mut bad, None).is_err());
}
