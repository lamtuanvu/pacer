//! The pacer skill and the skills enabled plugins contribute, written next to it
//! (`plugins/pacer-planners/skill.ts`).
use crate::{js, text::PACER_SKILL};
use pacer_agent_connect::{
    plan::{Plan, PlanEnv, PlanSkill},
    render::pretty,
};
use pacer_foundation::api::CoreError;
use serde_json::json;
use std::{collections::HashSet, path::Path};

/// Never a plugin's: that folder is pacer's own skill.
const RESERVED: &str = "pacer";

pub fn join(dir: &str, parts: &[&str]) -> String {
    let mut path = Path::new(dir).to_path_buf();
    path.extend(parts);
    path.to_string_lossy().into_owned()
}

/// `^[a-z0-9][a-z0-9-]{1,63}$`
pub fn usable_folder(name: &str) -> bool {
    let bytes = name.as_bytes();
    (2..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

pub fn pacer_skill_path(dir: &str) -> String {
    join(dir, &["skills", "pacer", "SKILL.md"])
}

/// A plugin skill file in the harness's native form: front matter with a checked name and a
/// one-line description inside a double-quoted YAML string, then the body.
pub fn render_plugin_skill(skill: &PlanSkill) -> String {
    let flat: String = {
        let mut out = String::new();
        let mut in_run = false;
        for c in skill.description.chars() {
            let control =
                matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}');
            if control {
                if !in_run {
                    out.push(' ');
                }
                in_run = true;
            } else {
                in_run = false;
                out.push(c);
            }
        }
        out
    };
    let trimmed = js::trim(&flat);
    let line = if trimmed.is_empty() {
        skill.installed_name.as_str()
    } else {
        trimmed
    };
    let body = skill.body.strip_prefix('\u{feff}').unwrap_or(&skill.body);
    let end = if body.ends_with('\n') { "" } else { "\n" };
    format!(
        "---\nname: {}\ndescription: {}\n---\n\n<!-- Installed by pacer from the plugin {}. -->\n\n{body}{end}",
        skill.installed_name,
        pretty(&json!(line)),
        skill.plugin
    )
}

/// Where a plugin skill is installed under a harness's skill folder, or `None` when its name is
/// not a usable folder name.
pub fn plugin_skill_path(dir: &str, skill: &PlanSkill) -> Option<String> {
    let name = &skill.installed_name;
    (usable_folder(name) && usable_folder(&skill.plugin) && name != RESERVED)
        .then(|| join(dir, &["skills", name, "SKILL.md"]))
}

/// The paths of the skills in `env`, in order, each once.
pub fn plugin_skill_texts(env: &PlanEnv, dir: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for skill in env.skills.iter().flatten() {
        let Some(path) = plugin_skill_path(dir, skill) else {
            continue;
        };
        let text = render_plugin_skill(skill);
        match out.iter_mut().find(|(p, _)| *p == path) {
            Some(entry) => entry.1 = text,
            None => out.push((path, text)),
        }
    }
    out
}

/// The recorded skill files under `dir`: `<dir>/skills/<name>/SKILL.md`, never the pacer skill.
fn recorded_plugin_skills(plan: &Plan, dir: &str) -> Vec<String> {
    let root = format!("{}/", join(dir, &["skills"]));
    plan.record
        .files
        .iter()
        .map(|f| f.path.clone())
        .filter(|path| {
            let Some(rest) = path.strip_prefix(&root) else {
                return false;
            };
            let parts: Vec<&str> = rest.split('/').collect();
            parts.len() == 2
                && parts[1] == "SKILL.md"
                && parts[0] != RESERVED
                && usable_folder(parts[0])
        })
        .collect()
}

/// Plugin skills next to the pacer skill. Each is written only where nothing of the person's is:
/// a file that exists and that pacer did not write is kept. A recorded file whose plugin is no
/// longer in the list goes away unless the person edited it. Without a list nothing is written
/// or removed.
pub fn install_plugin_skills(plan: &mut Plan, dir: &str) -> Result<(), CoreError> {
    let Some(skills) = plan.env.skills.clone() else {
        return Ok(());
    };
    let mut wanted: HashSet<String> = HashSet::new();
    // Names the host holds in place: not written, never retired.
    for name in &plan.env.skills_keep.clone() {
        if usable_folder(name) && name != RESERVED {
            wanted.insert(join(dir, &["skills", name, "SKILL.md"]));
        }
    }
    for skill in &skills {
        let path = plugin_skill_path(dir, skill).filter(|p| !wanted.contains(p));
        let Some(path) = path else {
            plan.notes.push(format!(
                "skipped skill {} of plugin {}: not a usable skill name",
                pretty(&json!(js::slice_units(&skill.installed_name, 80))),
                pretty(&json!(js::slice_units(&skill.plugin, 80)))
            ));
            continue;
        };
        wanted.insert(path.clone());
        plan.create_if_absent(&path, &render_plugin_skill(skill))?;
    }
    for path in recorded_plugin_skills(plan, dir) {
        if !wanted.contains(&path) {
            plan.remove_owned(&path)?;
        }
    }
    Ok(())
}

/// The pacer skill, then the plugin skills.
pub fn install_skill(plan: &mut Plan, dir: &str) -> Result<(), CoreError> {
    plan.edit(
        &pacer_skill_path(dir),
        |_| Ok(PACER_SKILL.to_string()),
        vec![],
        None,
    )?;
    install_plugin_skills(plan, dir)
}
