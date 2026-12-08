#![allow(clippy::unwrap_used)]
use std::path::Path;

#[test]
fn tool_command_and_check_methods_have_an_independent_generated_area() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let schema = root.join("docs/plugin-protocol.schema.json");
    let core = xtask::generate_for(
        &schema,
        &root.join("crates/plugin-protocol/src/generated.rs"),
    )
    .unwrap();
    let area = xtask::generate_for(
        &schema,
        &root.join("crates/plugin-contribution-protocol/src/generated.rs"),
    )
    .unwrap();
    assert!(core.contains("pub struct CallMetadata"));
    assert!(core.contains("pub struct ManifestContributesCanvasCheck"));
    assert!(core.contains("pub struct ManifestContributesMcpToolsItem"));
    assert!(core.contains("pub struct ManifestContributesAgentSkill"));
    for name in [
        "McpToolCallParams",
        "CommandRunParams",
        "CanvasCheckParams",
        "CanvasCheckResult",
        "CapabilityFsTreeListParams",
        "CapabilityFsTreeWriteResult",
    ] {
        assert!(!core.contains(&format!("pub struct {name} ")), "{name}");
        assert!(area.contains(&format!("pub struct {name} ")), "{name}");
    }
    assert!(!area.contains("pub struct CallMetadata"));
    assert!(!area.contains("pub struct ManifestContributesCanvasCheck"));
    for generated in [core, area] {
        let lines = generated
            .lines()
            .filter(|line| !line.trim().is_empty() && !line.trim().starts_with("//"))
            .count();
        assert!(lines <= 10_000, "area generated code has {lines} lines");
    }
}
