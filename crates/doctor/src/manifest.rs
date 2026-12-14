//! A read-only view of `install-manifest.json` for the checks. Records stay plain values; a
//! malformed file is an error the install check reports, never a crash.
use pacer_agent_connect::record::{Manifest, PlannerRecord};
use pacer_foundation::Ctx;

pub fn read(ctx: &Ctx) -> Result<Vec<(String, PlannerRecord)>, String> {
    let path = ctx.pacer_home.join("install-manifest.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.to_string()),
    };
    let manifest = Manifest::parse(&text).map_err(|e| e.to_string())?;
    manifest
        .planners
        .iter()
        .map(|(key, value)| {
            serde_json::from_value::<PlannerRecord>(value.clone())
                .map(|record| (key.clone(), record))
                .map_err(|e| format!("{key}: {e}"))
        })
        .collect()
}

/// `recordedAgent`: the integration agent a manifest key names.
pub fn recorded_agent(key: &str) -> Option<&str> {
    let agent = key.split('#').next()?;
    ["claude-code", "codex", "cursor", "opencode"]
        .contains(&agent)
        .then_some(agent)
}
