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
#![allow(clippy::result_large_err)]
use pacer_foundation::{Ctx, api::CoreError};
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
fn design_source(ctx: &Ctx) -> Option<SkillSource> {
    let config = pacer_plugin_ops::public_config(ctx).ok()?;
    let installed = config["installed"]
        .get(DESIGN_ID)
        .is_some_and(|g| !g.is_null());
    let disabled = config["disabled"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == DESIGN_ID));
    if !installed || disabled {
        return None;
    }
    Some(SkillSource {
        id: DESIGN_ID.to_string(),
        version: DESIGN_VERSION.to_string(),
        bundled: true,
        skills: vec![SkillEntry {
            name: DESIGN_SKILL.to_string(),
            description: DESIGN_DESCRIPTION.to_string(),
            file: DESIGN_FILE.to_string(),
        }],
        files: BTreeMap::from([(DESIGN_FILE.to_string(), DESIGN_BODY.to_string())]),
    })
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
        sources.extend(design_source(ctx));
        sources.sort_by(|a, b| a.id.cmp(&b.id));
        Some(sources)
    }
}

/// Whether the canonical `pacer-planners` bundle is on (`plugins.disabled` does not hold it).
pub fn bundle_enabled(ctx: &Ctx) -> Result<bool, CoreError> {
    let config = pacer_plugin_ops::public_config(ctx)?;
    Ok(!config["disabled"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == "pacer-planners")))
}

/// Whether the plugins folder can be read: an unreadable one is an error, not "no skills", so a
/// connect that cannot see the enabled plugins writes or retires nothing in silence.
#[allow(clippy::result_large_err)]
pub fn check(ctx: &Ctx) -> Result<(), CoreError> {
    Host::disk_only(HostConfig::from_ctx(ctx, None, false)).snapshot(ctx)?;
    Ok(())
}

/// The planners of one request: the canonical bundle first, then installed planner plugins the
/// serving host can run, with the enabled plugins' skills. With the bundle off and no host, an
/// agent has no planner (TypeScript answers `planner plugin unavailable` with no provider).
#[allow(clippy::result_large_err)]
pub fn registry(ctx: &Ctx) -> Result<pacer_agent_connect::ops::Registry, CoreError> {
    let lane = lane(ctx);
    Ok(pacer_planners::registry_for(
        ctx,
        Some(Arc::new(PluginSkillSources)),
        bundle_enabled(ctx)?,
        lane,
    ))
}

/// The way to the serving host's planner plugins, when this process runs one.
pub fn lane(ctx: &Ctx) -> Option<Arc<dyn pacer_planners::lease::ProviderLane>> {
    pacer_plugin_registry::serving_host().map(|host| {
        Arc::new(super::planner_lane::HostLane {
            host,
            ctx: ctx.clone(),
        }) as Arc<dyn pacer_planners::lease::ProviderLane>
    })
}

/// Whether this process can answer for a planner plugin: the bundle is on, or a serving host
/// runs the plugins.
pub fn answers_natively(ctx: &Ctx) -> bool {
    bundle_enabled(ctx)
        .is_ok_and(|bundle| bundle || pacer_plugin_registry::serving_host().is_some())
}
