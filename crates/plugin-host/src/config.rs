use pacer_plugin_protocol::Manifest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Read-only snapshot of the `plugins:` strategy section. TypeScript owns edits in P4a.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PluginsConfig {
    pub policy: Policy,
    pub disabled: Vec<String>,
    pub installed: HashMap<String, PluginGrant>,
    pub config: HashMap<String, HashMap<String, Value>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Policy {
    #[serde(deserialize_with = "policy_mode")]
    pub mode: String,
}
fn policy_mode<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let mode = String::deserialize(deserializer)?;
    if ["open", "closed"].contains(&mode.as_str()) {
        Ok(mode)
    } else {
        Err(serde::de::Error::custom("invalid policy mode"))
    }
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            mode: "open".into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PluginGrant {
    pub version: String,
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub surfaces: Vec<String>,
    #[serde(default)]
    pub workflows: Vec<String>,
    #[serde(default, rename = "mcpTools")]
    pub mcp_tools: Vec<String>,
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default, rename = "agentSkills")]
    pub agent_skills: Vec<String>,
    #[serde(default, rename = "canvasChecks")]
    pub canvas_checks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<bool>,
}

impl PluginsConfig {
    pub fn is_disabled(&self, id: &str) -> bool {
        self.disabled.iter().any(|item| item == id)
    }

    /// What a plugin that is not covered asks for, as the TS registry words it
    /// (`needs a grant for ...`): capability names, UI surface kinds, then the names of
    /// workflows, tools, commands, skills and the canvas check kind.
    pub fn needs_text(manifest: &Manifest) -> String {
        let mut parts: Vec<String> = manifest
            .capabilities
            .iter()
            .map(|capability| capability.name.to_string())
            .collect();
        let value = serde_json::to_value(&manifest.contributes).unwrap_or(Value::Null);
        if let Some(ui) = value.get("ui").and_then(Value::as_object) {
            for kind in ["activity", "panelTabs", "settings", "status"] {
                if ui
                    .get(kind)
                    .and_then(Value::as_array)
                    .is_some_and(|items| !items.is_empty())
                {
                    parts.push(format!("{kind} surfaces"));
                }
            }
        }
        let sorted = |mut names: Vec<String>| {
            names.sort();
            names
        };
        let named = |items: Option<&Value>| -> Vec<String> {
            items
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| item["name"].as_str().map(str::to_owned))
                .collect()
        };
        let workflows: Vec<String> = value["workflow"]
            .as_object()
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default();
        let canvas: Vec<String> = value["canvasCheck"]["kind"]["id"]
            .as_str()
            .map(|kind| vec![kind.to_owned()])
            .unwrap_or_default();
        for (word, names) in [
            ("workflow", sorted(workflows)),
            ("tool", sorted(named(value.get("mcpTools")))),
            ("command", sorted(named(value.get("commands")))),
            ("skill", sorted(named(value["agentSkill"].get("skills")))),
            ("design checks of canvas kind", canvas),
        ] {
            parts.extend(names.into_iter().map(|name| format!("{word} {name}")));
        }
        if parts.is_empty() {
            "needs a grant for no capabilities".to_owned()
        } else {
            format!("needs a grant for {}", parts.join(", "))
        }
    }

    pub fn grant_covers(&self, manifest: &Manifest) -> bool {
        let Some(grant) = self.installed.get(manifest.id.as_str()) else {
            return false;
        };
        // The TS registry checks capability names, UI surface kinds and the names of workflows,
        // tools, commands and skills; version is retained as audit data but is not part of coverage.
        if !manifest.capabilities.iter().all(|capability| {
            grant
                .capabilities
                .iter()
                .any(|name| name == &capability.name.to_string())
        }) {
            return false;
        }
        let Ok(value) = serde_json::to_value(&manifest.contributes) else {
            return false;
        };
        for (point, granted) in [
            ("mcpTools", &grant.mcp_tools),
            ("commands", &grant.commands),
        ] {
            let mut names = value[point].as_array().into_iter().flatten();
            if !names.all(|item| granted.iter().any(|name| item["name"] == name.as_str())) {
                return false;
            }
        }
        // A workflow name the grant does not list asks again, as in TypeScript (`consentNames`).
        let workflows = value["workflow"].as_object().into_iter().flatten();
        if !workflows
            .into_iter()
            .all(|(name, _)| grant.workflows.iter().any(|granted| granted == name))
        {
            return false;
        }
        let skills = value["agentSkill"]["skills"]
            .as_array()
            .into_iter()
            .flatten();
        if !skills.into_iter().all(|item| {
            grant
                .agent_skills
                .iter()
                .any(|name| item["name"] == name.as_str())
        }) {
            return false;
        }
        let kind = value["canvasCheck"]["kind"]["id"].as_str();
        if kind.is_some_and(|kind| !grant.canvas_checks.iter().any(|name| name == kind)) {
            return false;
        }
        let Some(ui) = value.get("ui").and_then(Value::as_object) else {
            return true;
        };
        ["activity", "panelTabs", "settings", "status"]
            .into_iter()
            .all(|kind| {
                ui.get(kind).and_then(Value::as_array).is_none_or(|items| {
                    items.is_empty() || grant.surfaces.iter().any(|surface| surface == kind)
                })
            })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::parse_manifest;

    #[test]
    fn default_and_grant_coverage_match_strategy() {
        let manifest = parse_manifest(serde_json::json!({"id":"fx-good","version":"1.0.0","publisher":"fixture","host":"^1","capabilities":[{"name":"log"}]})).unwrap();
        let empty = PluginsConfig::default();
        assert_eq!(empty.policy.mode, "open");
        assert!(!empty.grant_covers(&manifest));
        let configured: PluginsConfig = serde_json::from_value(
            serde_json::json!({"installed":{"fx-good":{"version":"0.9.0","capabilities":["log"]}}}),
        )
        .unwrap();
        assert!(configured.grant_covers(&manifest));
    }

    #[test]
    fn a_grant_covers_tools_and_commands_by_name() {
        let manifest = parse_manifest(serde_json::json!({"id":"fx-good","version":"1.0.0","publisher":"fixture","host":">=1.13.0","contributes":{"mcpTools":[{"name":"echo","description":"d","inputSchema":{"type":"object"}}],"commands":[{"name":"count","summary":"s"}]}})).unwrap();
        for (grant, covers) in [
            (serde_json::json!({}), false),
            (serde_json::json!({"mcpTools":["echo"]}), false),
            (
                serde_json::json!({"mcpTools":["other"],"commands":["count"]}),
                false,
            ),
            (
                serde_json::json!({"mcpTools":["echo"],"commands":["count"]}),
                true,
            ),
            (
                serde_json::json!({"mcpTools":["echo","old"],"commands":["count"]}),
                true,
            ),
        ] {
            let mut grant = grant;
            grant["version"] = "1.0.0".into();
            grant["capabilities"] = serde_json::json!([]);
            let configured: PluginsConfig =
                serde_json::from_value(serde_json::json!({"installed":{"fx-good":grant}})).unwrap();
            assert_eq!(configured.grant_covers(&manifest), covers, "{grant}");
        }
    }

    #[test]
    fn a_grant_covers_workflows_by_name() {
        let manifest = parse_manifest(serde_json::json!({"id":"fx-good","version":"1.0.0","publisher":"fixture","host":">=1.12.0","contributes":{"workflow":{"demo":{"title":"Demo"},"other":{"title":"Other"}}}})).unwrap();
        for (names, covers) in [
            (None, false),
            (Some(serde_json::json!(["demo"])), false),
            (Some(serde_json::json!(["demo", "other"])), true),
            (Some(serde_json::json!(["demo", "other", "old"])), true),
        ] {
            let mut grant = serde_json::json!({"version":"1.0.0","capabilities":[]});
            if let Some(names) = names {
                grant["workflows"] = names;
            }
            let configured: PluginsConfig =
                serde_json::from_value(serde_json::json!({"installed":{"fx-good":grant}})).unwrap();
            assert_eq!(configured.grant_covers(&manifest), covers, "{grant}");
            // A grant read here and written back keeps its workflow names.
            let written = serde_json::to_value(&configured.installed["fx-good"]).unwrap();
            assert_eq!(
                written.get("workflows"),
                grant.get("workflows").or(Some(&serde_json::json!([])))
            );
        }
    }

    #[test]
    fn a_grant_covers_skills_by_name() {
        let manifest = parse_manifest(serde_json::json!({"id":"fx-good","version":"1.0.0","publisher":"fixture","host":">=1.13.0","contributes":{"agentSkill":{"skills":[{"name":"design","description":"d","file":"design.md"},{"name":"review","description":"d","file":"review.md"}]}}})).unwrap();
        for (names, covers) in [
            (serde_json::json!([]), false),
            (serde_json::json!(["design"]), false),
            (serde_json::json!(["design", "other"]), false),
            (serde_json::json!(["design", "review"]), true),
            (serde_json::json!(["design", "review", "old"]), true),
        ] {
            let grant =
                serde_json::json!({"version":"1.0.0","capabilities":[],"agentSkills":names});
            let configured: PluginsConfig =
                serde_json::from_value(serde_json::json!({"installed":{"fx-good":grant}})).unwrap();
            assert_eq!(configured.grant_covers(&manifest), covers, "{names}");
        }
        // No grant field at all covers no skill.
        let bare: PluginsConfig = serde_json::from_value(
            serde_json::json!({"installed":{"fx-good":{"version":"1.0.0","capabilities":[]}}}),
        )
        .unwrap();
        assert!(!bare.grant_covers(&manifest));
    }

    #[test]
    fn a_grant_covers_canvas_checks_by_kind() {
        let manifest = parse_manifest(serde_json::json!({"id":"fx-good","version":"1.0.0","publisher":"fixture","host":">=1.13.0","contributes":{"canvasCheck":{"kind":{"id":"design","title":"Design"}}}})).unwrap();
        for (names, covers) in [
            (serde_json::json!([]), false),
            (serde_json::json!(["other"]), false),
            (serde_json::json!(["design"]), true),
            (serde_json::json!(["design", "old"]), true),
        ] {
            let grant =
                serde_json::json!({"version":"1.0.0","capabilities":[],"canvasChecks":names});
            let configured: PluginsConfig =
                serde_json::from_value(serde_json::json!({"installed":{"fx-good":grant}})).unwrap();
            assert_eq!(configured.grant_covers(&manifest), covers, "{names}");
        }
        let bare: PluginsConfig = serde_json::from_value(
            serde_json::json!({"installed":{"fx-good":{"version":"1.0.0","capabilities":[]}}}),
        )
        .unwrap();
        assert!(!bare.grant_covers(&manifest));
    }
}
