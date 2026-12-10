//! Install records: recorded files intact, the pacer skill, plugin skills and the legacy guard.
//! Reads only; a repair is the remedy's operation, run by the person.
use super::hooks::{claude_target, connectable_agent};
use crate::{
    env::DoctorEnv,
    manifest,
    model::{Check, Level, remedies},
    registry::DoctorCheck,
};
use pacer_agent_connect::{
    fsx::sha256_hex,
    record::{FileChange, PlannerRecord},
    undo::pieces_present,
};
use pacer_config::strategy::load_strategy;
use serde_json::Value;
use std::path::Path;

pub struct InstallChecks;

/// `readText`: a regular file's text, or none when it is missing or not a plain file.
fn read_text(path: &str) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    std::fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn file_intact(file: &FileChange) -> bool {
    if file.action == "moved" {
        return !Path::new(&file.path).exists()
            && file
                .backup
                .as_deref()
                .is_some_and(|b| Path::new(b).exists());
    }
    let Some(text) = read_text(&file.path) else {
        return false;
    };
    file.after_hash.as_deref() == Some(sha256_hex(text.as_bytes()).as_str())
        || (!file.undo.is_empty() && pieces_present(&text, &file.undo))
}

/// `<folder>/skills/<name>/SKILL.md` where the name is a plugin skill's, never pacer's own.
fn is_plugin_skill_file(path: &str) -> bool {
    let Some(rest) = path.strip_suffix("/SKILL.md") else {
        return false;
    };
    let Some((_, name)) = rest.rsplit_once("/skills/") else {
        return false;
    };
    let mut chars = name.chars();
    let first = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    (2..=64).contains(&name.len())
        && first
        && name != "pacer"
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

impl DoctorCheck for InstallChecks {
    fn id(&self) -> &'static str {
        "Installs"
    }

    fn reads_agent_folders(&self) -> bool {
        true
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        let ctx = &env.ctx;
        let strategy = load_strategy(&ctx.pacer_home).ok();
        let mut checks = match manifest::read(ctx) {
            Err(error) => vec![Check::warn("Installs", error)],
            Ok(records) if records.is_empty() => {
                // A home with a service and no connected agent is a fresh one, not a fault.
                vec![Check::info("Installs", "no install records")]
            }
            Ok(records) => records
                .iter()
                .flat_map(|(target, record)| record_checks(strategy.as_ref(), target, record))
                .collect(),
        };
        if ctx
            .home
            .join(".claude/scripts/budget/subagent_guard.py")
            .exists()
        {
            let mut check = Check::warn("Legacy guard", "legacy subagent_guard.py present")
                .fix("pacer install claude-code migrates it");
            if let Some(agent) =
                connectable_agent(strategy.as_ref(), None, &claude_target(strategy.as_ref()))
            {
                check = check.remedy(remedies::review(&agent));
            }
            checks.push(check);
        }
        checks
    }
}

fn record_checks(strategy: Option<&Value>, target: &str, record: &PlannerRecord) -> Vec<Check> {
    let plugin_skills: Vec<&FileChange> = record
        .files
        .iter()
        .filter(|f| is_plugin_skill_file(&f.path))
        .collect();
    // A plugin skill the person edited is theirs: it is reported, never a repair.
    let edited: Vec<&str> = plugin_skills
        .iter()
        .filter(|f| !file_intact(f) && read_text(&f.path).is_some())
        .map(|f| f.path.as_str())
        .collect();
    let broken: Vec<&str> = record
        .files
        .iter()
        .filter(|f| !file_intact(f) && !edited.contains(&f.path.as_str()))
        .map(|f| f.path.as_str())
        .collect();
    let agent = connectable_agent(strategy, None, target);
    let review = |check: Check| match &agent {
        Some(agent) => check.remedy(remedies::review(agent)),
        None => check,
    };
    let mut checks = Vec::new();
    for skill in record
        .files
        .iter()
        .filter(|f| f.path.ends_with("/skills/pacer/SKILL.md"))
    {
        let intact = file_intact(skill);
        let mut check = Check::new(
            format!("Skill {target}"),
            if intact { Level::Ok } else { Level::Warn },
            skill.path.clone(),
        );
        if !intact {
            check = review(check.fix(format!("pacer install {target}")));
        }
        checks.push(check);
    }
    if !plugin_skills.is_empty() {
        let missing: Vec<&str> = plugin_skills
            .iter()
            .filter(|f| read_text(&f.path).is_none())
            .map(|f| f.path.as_str())
            .collect();
        let name = format!("Plugin skills {target}");
        checks.push(if !missing.is_empty() {
            review(
                Check::warn(name, format!("missing: {}", missing.join(", ")))
                    .fix(format!("pacer install {target}")),
            )
        } else if !edited.is_empty() {
            Check::info(
                name,
                format!("you changed, so pacer leaves: {}", edited.join(", ")),
            )
        } else {
            Check::ok(name, format!("{} installed", plugin_skills.len()))
        });
    }
    let name = format!("Install {target}");
    checks.push(if broken.is_empty() {
        Check::ok(
            name,
            "installed files intact (configuration only; runtime unverified)",
        )
    } else {
        let service = record.planner == "service";
        let check = Check::warn(name, format!("missing or changed: {}", broken.join(", "))).fix(
            if service {
                "pacer service install".to_owned()
            } else {
                format!("pacer install {target}")
            },
        );
        if service {
            check.remedy(remedies::service("Install service"))
        } else {
            review(check)
        }
    });
    checks
}
