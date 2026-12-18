//! The skills enabled plugins contribute, collected natively for the planner installer
//! (`PluginRegistry.agentSkillSources` of `src/plugins/registry.ts`): every plugin folder whose
//! manifest has `contributes.agentSkill` and whose state is enabled (`idle`, `starting`, `ready`) or
//! `failing`, with the manifest's skill entries. Bodies are not read here: an installed plugin's
//! text is the snapshot taken when it was enabled (`plugin-skills/<id>.json`), which
//! `pacer_planners::skill_sources::skills_for` reads. The one bundled plugin that contributes a
//! skill, `pacer-design`, carries its text in the binary (`plugins/pacer-design/skill/design.md`,
//! as `plugins/bundled.ts` embeds it) and counts only while the person has it on: it is off by
//! default, so it is enabled when `plugins.installed` holds it and `plugins.disabled` does not
//! (`registry.ts` `offByDefault`).
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_planners::skill_sources::{SkillEntry, SkillSource, SkillSources};
use pacer_plugin_registry::{Host, HostConfig};
use std::{collections::BTreeMap, sync::Arc};

pub struct PluginSkillSources;

const DESIGN_ID: &str = "pacer-design";
/// `plugins/pacer-design/manifest.ts` (`contributes.agentSkill`) and its embedded file.
const DESIGN_VERSION: &str = "0.1.0";
const DESIGN_SKILL: &str = "pacer-design";
const DESIGN_DESCRIPTION: &str = "Design boards on pacer's canvas with a design system, check them, and revise them with the person's comments.";
const DESIGN_FILE: &str = "skill/design.md";
const DESIGN_BODY: &str = include_str!("../../../../plugins/pacer-design/skill/design.md");

/// The bundled design plugin's skill while the person has it on (`plugins.installed` has it,
/// `plugins.disabled` does not); `None` while it is off, the state of a fresh install.
fn design_source(ctx: &Ctx) -> Result<Option<SkillSource>, CoreError> {
    let config = pacer_plugin_ops::public_config(ctx)?;
    let installed = config["installed"]
        .get(DESIGN_ID)
        .is_some_and(|g| !g.is_null());
    let disabled = config["disabled"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == DESIGN_ID));
    if !installed || disabled {
        return Ok(None);
    }
    Ok(Some(SkillSource {
        id: DESIGN_ID.to_string(),
        version: DESIGN_VERSION.to_string(),
        bundled: true,
        skills: vec![SkillEntry {
            name: DESIGN_SKILL.to_string(),
            description: DESIGN_DESCRIPTION.to_string(),
            file: DESIGN_FILE.to_string(),
        }],
        files: BTreeMap::from([(DESIGN_FILE.to_string(), DESIGN_BODY.to_string())]),
    }))
}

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
        // An unreadable plugin config cannot be collected, as an unreadable plugins folder cannot.
        sources.extend(design_source(ctx).ok()?);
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
