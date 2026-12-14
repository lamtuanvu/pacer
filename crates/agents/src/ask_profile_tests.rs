#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use pacer_hooks::{AskProfile, McpServerSpec};

fn profile() -> PermissionProfile {
    PermissionProfile::Ask(
        AskProfile::new(
            McpServerSpec::new(
                "pacer",
                "pacer",
                vec!["mcp".into(), "--assistant".into()],
                vec![],
            )
            .unwrap(),
            vec!["tasks_list".into()],
        )
        .unwrap(),
    )
}

#[test]
fn only_injected_tools_are_approved_with_confirmed_health() {
    let p = profile();
    for tool in [
        "Bash",
        "Write",
        "WebFetch",
        "mcp__evil__tasks_list",
        "mcp__pacer__unknown",
    ] {
        let msg = json!({"type":"control_request","request_id":"a","request":{"subtype":"can_use_tool","tool_name":tool}});
        assert!(!respond(Adapter::Claude, &msg, &p, true).unwrap().2);
    }
    let msg = json!({"type":"control_request","request_id":"a","request":{"subtype":"can_use_tool","tool_name":"mcp__pacer__tasks_list"}});
    assert!(respond(Adapter::Claude, &msg, &p, true).unwrap().2);
    assert!(!respond(Adapter::Claude, &msg, &p, false).unwrap().2);
    for kind in ["execute", "edit", "fetch", "other", ""] {
        let msg = json!({"id":1,"method":"session/request_permission","params":{"toolCall":{"kind":kind,"title":"pacer_tasks_list"},"options":[{"kind":"allow_once","optionId":"once"},{"kind":"reject_once","optionId":"no"}]}});
        assert_eq!(
            respond(Adapter::Acp, &msg, &p, true).unwrap().2,
            ["other", ""].contains(&kind)
        );
        assert!(!respond(Adapter::Acp, &msg, &p, false).unwrap().2);
    }
    for kind in [json!(true), json!(12), json!({"execute":true}), json!([])] {
        let msg = json!({"id":1,"method":"session/request_permission","params":{"toolCall":{"kind":kind,"title":"pacer_tasks_list"},"options":[{"kind":"allow_once","optionId":"once"}]}});
        assert!(!respond(Adapter::Acp, &msg, &p, true).unwrap().2);
    }
    let good = json!({"id":2,"method":"mcpServer/elicitation/request","params":{"serverName":"pacer","_meta":{"codex_approval_kind":"mcp_tool_call"},"requestedSchema":{"type":"object","properties":{}}}});
    assert!(respond(Adapter::Codex, &good, &p, true).unwrap().2);
    let mut bad = good.clone();
    bad["params"]["requestedSchema"]["properties"]["command"] = json!({"type":"string"});
    assert!(!respond(Adapter::Codex, &bad, &p, true).unwrap().2);
}

#[test]
fn ask_argv_has_restrictions_and_no_grant_values() {
    let a = argv(
        Adapter::Claude,
        Some("sonnet"),
        None,
        "/tmp/private/system.txt",
        "/tmp/pacer",
        true,
    )
    .unwrap();
    assert!(a.contains(&"--tools=".into()));
    assert!(a.contains(&"--permission-mode=dontAsk".into()));
    assert!(a.contains(&"--setting-sources=".into()));
    let mcp = a.iter().find(|s| s.starts_with("--mcp-config=")).unwrap();
    assert!(mcp.contains("${PACER_ASSISTANT_GRANT}"));
    assert!(!mcp.contains("pag_"));
    assert!(argv(Adapter::Claude, None, Some("--bad"), "/s", "pacer", true).is_err());
    assert!(argv(Adapter::Codex, Some("--bad"), None, "/s", "pacer", true).is_err());
    assert_eq!(
        argv(Adapter::Codex, None, None, "/s", "pacer", true).unwrap(),
        ["codex", "-s", "read-only", "-a", "never", "app-server"]
    );
}

#[test]
fn unknown_harnesses_and_managed_config_fail_closed() {
    assert!(supported(Adapter::Claude, Some("2.1.332"), &[]).is_err());
    assert!(
        supported(
            Adapter::Claude,
            Some("2.2.0"),
            &["interrupt_receipt_v1".into()]
        )
        .is_err()
    );
    assert!(supported(Adapter::Codex, Some("0.173.0"), &[]).is_err());
    assert!(supported(Adapter::Acp, Some("2.2.3"), &["acp:1".into()]).is_ok());
    assert!(
        codex_config(
            &json!({"config":{},"origins":{"features.shell_tool":{"name":{"type":"mdm"}}}})
        )
        .is_err()
    );
    let cfg = codex_config(&json!({"config":{"mcp_servers":{"other":{}}},"origins":{}})).unwrap();
    assert_eq!(cfg["mcp_servers.other.enabled"], false);
    assert_eq!(cfg["features.shell_tool"], false);
    assert!(assert_codex_gates(&json!({"approvalPolicy":"never","sandbox":"read-only"})).is_err());
}
