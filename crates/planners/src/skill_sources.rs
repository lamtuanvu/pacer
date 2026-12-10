//! The skills enabled plugins contribute, chosen for the planners (`plannerSkillsFor` of
//! `src/install/plugin-skills.ts`): bodies read from the embedded files of a bundled plugin or from
//! the text taken when a plugin was enabled, no two with one installed name, none named like pacer's
//! own, within the count and size caps, and a plugin whose taken text is gone held in place.
//!
//! Which plugins are enabled is the plugin owner's to say (a [`SkillSources`]); until a build
//! provides one, a connect writes and removes no plugin skill (`Targets::skills` is `None`).
use crate::skill::usable_folder;
use pacer_agent_connect::plan::PlanSkill;
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

pub const BODY_MAX_BYTES: usize = 32 * 1024;
pub const SKILLS_MAX: usize = 16;
pub const SERIALIZED_MAX_BYTES: usize = 512 * 1024;
pub const KEEP_MAX: usize = 64;
const RESERVED: &str = "pacer";

/// One skill a plugin's manifest declares: the file holds its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub file: String,
}

/// An enabled plugin that contributes skills.
#[derive(Clone, Debug)]
pub struct SkillSource {
    pub id: String,
    pub version: String,
    pub bundled: bool,
    pub skills: Vec<SkillEntry>,
    /// The embedded files of a bundled plugin.
    pub files: BTreeMap<String, String>,
}

/// The enabled plugins with skills; `None` when they cannot be collected.
pub trait SkillSources: Send + Sync {
    fn sources(&self, ctx: &Ctx) -> Option<Vec<SkillSource>>;
}

/// What a connect gets: the list to write, the names to leave in place, and what was left out.
#[derive(Debug, Default, PartialEq)]
pub struct SkillsFor {
    pub skills: Vec<PlanSkill>,
    pub skipped: Vec<String>,
    pub held: Vec<String>,
    pub keep: Vec<String>,
    /// `false`: send nothing at all (an absent list removes nothing).
    pub send: bool,
    pub notes: Vec<String>,
}

fn installed_name(plugin: &str, name: &str) -> String {
    if name == plugin {
        plugin.to_string()
    } else {
        format!("{plugin}-{name}")
    }
}

/// The text taken at enable time: its version, the skills (name, description, body) and what was
/// left out then.
type Taken = (String, Vec<(String, String, String)>, Vec<String>);

/// What the text taken at enable time says, or why it cannot be used.
fn snapshot(ctx: &Ctx, id: &str) -> Result<Taken, &'static str> {
    let path = ctx
        .pacer_home
        .join("plugin-skills")
        .join(format!("{id}.json"));
    if !Path::new(&path).exists() {
        return Err("missing");
    }
    let value: Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or("damaged")?;
    let text = |v: &Value, max: usize| {
        v.as_str()
            .filter(|s| s.encode_utf16().count() <= max)
            .map(str::to_string)
    };
    let map = value.as_object().ok_or("damaged")?;
    let keys_ok = map
        .keys()
        .all(|k| ["schema", "version", "skills", "skipped"].contains(&k.as_str()));
    if !keys_ok || map.get("schema") != Some(&json!(1)) {
        return Err("damaged");
    }
    let version = text(map.get("version").ok_or("damaged")?, 64).ok_or("damaged")?;
    let mut skills = Vec::new();
    for s in map
        .get("skills")
        .and_then(Value::as_array)
        .filter(|a| a.len() <= 16)
        .ok_or("damaged")?
    {
        let o = s.as_object().filter(|o| o.len() == 3).ok_or("damaged")?;
        let name = text(o.get("name").ok_or("damaged")?, 64)
            .filter(|n| !n.is_empty())
            .ok_or("damaged")?;
        let description = text(o.get("description").ok_or("damaged")?, 1024).ok_or("damaged")?;
        let body = o
            .get("body")
            .and_then(Value::as_str)
            .ok_or("damaged")?
            .to_string();
        skills.push((name, description, body));
    }
    let skipped = map
        .get("skipped")
        .and_then(Value::as_array)
        .filter(|a| a.len() <= 16)
        .ok_or("damaged")?
        .iter()
        .map(|v| text(v, 1024).ok_or("damaged"))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((version, skills, skipped))
}

struct Entry {
    plugin: String,
    name: String,
    skill: Option<(String, String)>,
}

/// `plannerSkillsFor`: a fixed order (plugin id, then name), the first plugin keeps a name.
pub fn skills_for(ctx: &Ctx, sources: &[SkillSource]) -> SkillsFor {
    let (mut skipped, mut held, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    let mut entries: Vec<Entry> = Vec::new();
    for source in sources {
        if !usable_folder(&source.id) {
            skipped.push(format!(
                "plugin {} was not read: not a plugin id",
                source.id
            ));
            continue;
        }
        if source.bundled {
            for entry in &source.skills {
                let label = format!("skill {} of plugin {}", entry.name, source.id);
                let body = match source.files.get(&entry.file) {
                    None => Err("a bundled plugin must embed its skill files"),
                    Some(t) if t.len() > BODY_MAX_BYTES => Err("the body is over 32768 bytes"),
                    Some(t) if t.trim().is_empty() => Err("the file is empty"),
                    Some(t) => Ok(t.clone()),
                };
                match body {
                    Ok(body) => entries.push(Entry {
                        plugin: source.id.clone(),
                        name: entry.name.clone(),
                        skill: Some((entry.description.clone(), body)),
                    }),
                    Err(why) => skipped.push(format!("{label} was not installed: {why}")),
                }
            }
            continue;
        }
        match snapshot(ctx, &source.id) {
            Err(state) => {
                held.push(source.id.clone());
                entries.extend(source.skills.iter().map(|e| Entry {
                    plugin: source.id.clone(),
                    name: e.name.clone(),
                    skill: None,
                }));
                skipped.push(format!(
                    "skills of plugin {} were left as they are: the text taken when it was enabled is {state}; enable the plugin again",
                    source.id
                ));
            }
            Ok((version, skills, was_skipped)) => {
                entries.extend(skills.into_iter().map(|(name, description, body)| Entry {
                    plugin: source.id.clone(),
                    name,
                    skill: Some((description, body)),
                }));
                skipped.extend(was_skipped);
                if version != source.version {
                    notes.push(format!(
                        "plugin {} is version {} but its skills were taken from {version}; enable it again to install the new ones",
                        source.id, source.version
                    ));
                }
            }
        }
    }
    entries.sort_by(|a, b| {
        pacer_js_json::js_semantics::locale_compare(&a.plugin, &b.plugin).then(
            pacer_js_json::js_semantics::locale_compare(&a.name, &b.name),
        )
    });
    let mut owner: BTreeMap<String, (String, String)> = BTreeMap::new();
    let (mut kept, mut keep): (Vec<PlanSkill>, Vec<String>) = (Vec::new(), Vec::new());
    let mut full = false;
    for entry in entries {
        let name = installed_name(&entry.plugin, &entry.name);
        let label = format!("skill {} of plugin {}", entry.name, entry.plugin);
        if name == RESERVED {
            skipped.push(format!(
                "{label} was not installed: {RESERVED} is the name of pacer's own skill"
            ));
            continue;
        }
        if let Some((first_name, first_plugin)) = owner.get(&name) {
            skipped.push(format!(
                "{label} was not installed: it would be installed as {name}, which skill {first_name} of plugin {first_plugin} already has"
            ));
            continue;
        }
        owner.insert(name.clone(), (entry.name.clone(), entry.plugin.clone()));
        let Some((description, body)) = entry.skill else {
            keep.push(name);
            continue;
        };
        if full {
            skipped.push(format!(
                "{label} was not installed: the skills of enabled plugins are over the size limit"
            ));
            continue;
        }
        let next = PlanSkill {
            plugin: entry.plugin.clone(),
            name: entry.name.clone(),
            installed_name: name,
            description,
            body,
        };
        let serialized = |list: &[&PlanSkill]| {
            Value::Array(
                list.iter()
                    .map(|s| json!({"plugin": s.plugin, "name": s.name, "installedName": s.installed_name, "description": s.description, "body": s.body}))
                    .collect(),
            )
            .to_string()
            .len()
        };
        let probe: Vec<&PlanSkill> = kept.iter().chain([&next]).collect();
        if kept.len() >= SKILLS_MAX || serialized(&probe) > SERIALIZED_MAX_BYTES {
            full = true;
            let why = if kept.len() >= SKILLS_MAX {
                format!("{SKILLS_MAX} skill")
            } else {
                "size".to_string()
            };
            skipped.push(format!(
                "{label} was not installed: the skills of enabled plugins are over the {why} limit"
            ));
            continue;
        }
        kept.push(next);
    }
    if keep.len() > KEEP_MAX {
        skipped.push(format!(
            "no plugin skills were installed: more than {KEEP_MAX} skills are held in place, and a skill left off the list would lose its file"
        ));
        return SkillsFor {
            skipped,
            held,
            notes,
            ..SkillsFor::default()
        };
    }
    keep.sort();
    SkillsFor {
        skills: kept,
        skipped,
        held,
        keep,
        send: true,
        notes,
    }
}
