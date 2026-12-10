//! Rust-side validation of `docs/plugin-protocol.schema.json`, now a hand-owned file (P1).
//!
//! The checks are structural: they catch a hand edit that would leave the file unusable for
//! `cargo xtask gen`, the docs renderer or an SDK, without needing the zod definitions.
use serde_json::Value;
use std::{fs, path::Path};

pub const SCHEMA: &str = "docs/plugin-protocol.schema.json";

fn semver(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

fn refs(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| refs(v, found)),
        Value::Object(map) => {
            for (key, inner) in map {
                match (key.as_str(), inner.as_str()) {
                    ("$ref", Some(target)) => found.push(target.to_string()),
                    _ => refs(inner, found),
                }
            }
        }
        _ => {}
    }
}

/// Problems with a plugin schema bundle; empty when it is sound.
pub fn problems(schema: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let title = schema.get("title").and_then(Value::as_str).unwrap_or("");
    let version = schema.get("version").and_then(Value::as_str).unwrap_or("");
    if !semver(version) {
        out.push(format!("version `{version}` is not major.minor.patch"));
    }
    if title != format!("pacer plugin protocol {version}") {
        out.push(format!("title `{title}` does not name version {version}"));
    }
    let Some(defs) = schema.get("$defs").and_then(Value::as_object) else {
        out.push("no $defs object".into());
        return out;
    };
    for (name, def) in defs {
        if !def.is_object() && !def.is_boolean() {
            out.push(format!("definition `{name}` is not a schema"));
        }
        if def.get("$schema").is_some() {
            out.push(format!("definition `{name}` carries its own $schema"));
        }
        let mut found = Vec::new();
        refs(def, &mut found);
        for target in found {
            match target.strip_prefix("#/$defs/") {
                Some(t) if defs.contains_key(t) => {}
                _ => out.push(format!(
                    "definition `{name}` has unresolved $ref `{target}`"
                )),
            }
        }
        // Method definitions come in pairs: `<method>.params` and `<method>.result`.
        if let Some(method) = name
            .strip_suffix(".params")
            .filter(|_| !name.contains("___"))
        {
            if !defs.contains_key(&format!("{method}.result")) {
                out.push(format!(
                    "method `{method}` has params but no result definition"
                ));
            }
        } else if let Some(method) = name
            .strip_suffix(".result")
            .filter(|_| !name.contains("___"))
            && !defs.contains_key(&format!("{method}.params"))
        {
            out.push(format!(
                "method `{method}` has a result but no params definition"
            ));
        }
    }
    out
}

pub fn check(root: &Path) -> Result<(), String> {
    let path = root.join(SCHEMA);
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("{SCHEMA}: {e}"))?;
    let found = problems(&value);
    if found.is_empty() {
        Ok(())
    } else {
        Err(format!("{SCHEMA} is invalid:\n  {}", found.join("\n  ")))
    }
}
