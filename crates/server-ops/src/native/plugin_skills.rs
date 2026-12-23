//! The skills enabled plugins contribute, collected natively for the planner installer
//! (`PluginRegistry.agentSkillSources` of `src/plugins/registry.ts`): every plugin whose
//! manifest has `contributes.agentSkill` and whose state is enabled (`idle`, `starting`, `ready`) or
//! `failing`, with the manifest's skill entries. Bodies are not read here: an installed plugin's
//! text is the snapshot taken when it was enabled (`plugin-skills/<id>.json`), which
//! `pacer_planners::skill_sources::skills_for` reads. The one bundled plugin that contributes a
//! skill, `pacer-design`, carries its text in the binary (`pacer_design::SKILL`) and counts only while its table row is on (`pacer_plugin_ops::bundled`):
//! it is off by default, so it is on once a stored grant covers it and `plugins.disabled` does not hold it.
#![allow(clippy::result_large_err)]
use pacer_foundation::{Ctx, api::CoreError};
use pacer_planners::skill_sources::{SkillEntry, SkillSource, SkillSources};
use pacer_plugin_registry::{Host, HostConfig};
use std::{collections::BTreeMap, sync::Arc};

pub struct PluginSkillSources;

/// The embedded text of a bundled plugin's skill file (`BundledPlugin.files`).
fn bundled_files(id: &str) -> BTreeMap<String, String> {
    match id {
        "pacer-design" => BTreeMap::from([(
            "skill/design.md".to_string(),
            pacer_design::SKILL.to_string(),
        )]),
        _ => BTreeMap::new(),
    }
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
                bundled: entry.bundled,
                skills: listed
                    .iter()
                    .map(|s| SkillEntry {
                        name: text(&s["name"]),
                        description: text(&s["description"]),
                        file: text(&s["file"]),
                    })
                    .collect(),
                files: if entry.bundled {
                    bundled_files(&entry.id)
                } else {
                    BTreeMap::new()
                },
            });
        }
        // An unreadable plugin config cannot be collected, as an unreadable plugins folder cannot.
        sources.sort_by(|a, b| a.id.cmp(&b.id));
        Some(sources)
    }
}

/// Whether the canonical `pacer-planners` bundle is on (`plugins.disabled` does not hold it).
pub fn bundle_enabled(ctx: &Ctx) -> Result<bool, CoreError> {
    pacer_planners::bundle_enabled(ctx)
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
    Ok(pacer_planner_host::registry_for(
        ctx,
        Some(Arc::new(PluginSkillSources)),
        bundle_enabled(ctx)?,
        lane,
    ))
}

/// The way to the serving host's planner plugins, when this process runs one.
pub fn lane(ctx: &Ctx) -> Option<Arc<dyn pacer_planner_host::lease::ProviderLane>> {
    pacer_plugin_registry::serving_host().map(|host| {
        Arc::new(super::planner_lane::HostLane {
            host,
            ctx: ctx.clone(),
            handle: None,
        }) as Arc<dyn pacer_planner_host::lease::ProviderLane>
    })
}

/// Whether this process can answer for a planner plugin: the bundle is on, or a serving host
/// runs the plugins.
pub fn answers_natively(ctx: &Ctx) -> bool {
    bundle_enabled(ctx)
        .is_ok_and(|bundle| bundle || pacer_plugin_registry::serving_host().is_some())
}

/// The skill files of connected agents after plugin `id` was enabled (`taking`), disabled or removed.
pub fn follow(ctx: &Ctx, id: &str, taking: bool) -> Vec<String> {
    let host = Host::disk_only(HostConfig::from_ctx(ctx, None, false));
    let (Some(sources), Ok(entries)) = (PluginSkillSources.sources(ctx), host.snapshot(ctx)) else {
        return vec!["skills were not updated: the plugins cannot be read".into()];
    };
    let entry = entries.iter().find(|entry| entry.id == id);
    let manifest = entry.and_then(|entry| entry.manifest.as_ref());
    // An installed plugin's folder has its id's name.
    let dir = pacer_plugin_registry::guard::plugins_root(&ctx.pacer_home).join(id);
    let change = pacer_planners::skill_sync::Change {
        id,
        taking,
        contributes: manifest.is_some_and(|m| m["contributes"]["agentSkill"].is_object()),
        dir: entry.filter(|entry| !entry.bundled).map(|_| dir.as_path()),
    };
    pacer_planners::skill_sync::sync(ctx, &change, &sources, || registry(ctx))
}
