//! The skills enabled plugins contribute, collected natively for the planner installer
//! (`PluginRegistry.agentSkillSources` of `src/plugins/registry.ts`): every plugin folder whose
//! manifest has `contributes.agentSkill` and whose state is enabled (`idle`, `starting`, `ready`) or
//! `failing`, with the manifest's skill entries. Bodies are not read here: an installed plugin's
//! text is the snapshot taken when it was enabled (`plugin-skills/<id>.json`), which
//! `pacer_planners::skill_sources::skills_for` reads. No bundled plugin contributes skills.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_planners::skill_sources::{SkillEntry, SkillSource, SkillSources};
use pacer_plugin_registry::{Host, HostConfig};
use std::{collections::BTreeMap, sync::Arc};

pub struct PluginSkillSources;

impl SkillSources for PluginSkillSources {
    fn sources(&self, ctx: &Ctx) -> Option<Vec<SkillSource>> {
        let host = Host::disk_only(HostConfig::from_ctx(ctx, None, false));
        let mut sources = Vec::new();
        for entry in host.snapshot(ctx).ok()? {
            if !matches!(
                entry.state.as_str(),
                "idle" | "starting" | "ready" | "failing"
            ) {
                continue;
            }
            let Some(manifest) = &entry.manifest else {
                continue;
            };
            let Some(listed) = manifest["contributes"]["agentSkill"]["skills"].as_array() else {
                continue;
            };
            let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
            sources.push(SkillSource {
                id: entry.id.clone(),
                version: text(&manifest["version"]),
                bundled: false,
                skills: listed
                    .iter()
                    .map(|s| SkillEntry {
                        name: text(&s["name"]),
                        description: text(&s["description"]),
                        file: text(&s["file"]),
                    })
                    .collect(),
                files: BTreeMap::new(),
            });
        }
        sources.sort_by(|a, b| a.id.cmp(&b.id));
        Some(sources)
    }
}

/// Refuses before an install: an unreadable plugins folder, or a disabled `pacer-planners` bundle: TypeScript then asks another planner plugin, and this build
/// has none (a `planner` contribution is refused at discovery), so it is `planner plugin
/// unavailable`, as TypeScript answers with no other provider.
#[allow(clippy::result_large_err)]
pub fn check(ctx: &Ctx, agent: &str) -> Result<(), CoreError> {
    let config = pacer_plugin_ops::public_config(ctx)?;
    if config["disabled"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == "pacer-planners"))
    {
        return Err(CoreError::new(
            Code::PluginUnavailable,
            format!("planner plugin unavailable: {agent}"),
        ));
    }
    // An unreadable plugins folder is an error, not "no skills": a connect that cannot see the
    // enabled plugins must not write or retire their skills in silence.
    Host::disk_only(HostConfig::from_ctx(ctx, None, false)).snapshot(ctx)?;
    Ok(())
}

/// The compiled-in planners with the enabled plugins' skills.
pub fn registry() -> pacer_agent_connect::ops::Registry {
    pacer_planners::registry_with(Some(Arc::new(PluginSkillSources)))
}
