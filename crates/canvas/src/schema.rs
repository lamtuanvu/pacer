use crate::{internal, invalid};
use pacer_foundation::api::CoreError;
use serde_json::{Value, json};
use std::collections::HashSet;
fn id(s: &str, min: usize) -> bool {
    (min..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && s.as_bytes().first().is_some_and(|b| *b != b'-')
}
fn pick(value: &Value, names: &[&str]) -> Value {
    let mut out = json!({});
    for name in names {
        if let Some(v) = value.get(name) {
            out[name] = v.clone();
        }
    }
    out
}
pub fn parse(bytes: &[u8]) -> Result<Value, CoreError> {
    let raw: Value = serde_json::from_slice(bytes)
        .map_err(|e| invalid(format!("canvas.json is not valid JSON: {e}")))?;
    validate(raw)
}
pub fn validate(raw: Value) -> Result<Value, CoreError> {
    if raw["v"] != 1 {
        return Err(invalid("unsupported canvas index version; expected 1"));
    }
    if raw["name"].as_str().is_none_or(str::is_empty) {
        return Err(invalid("name must be a non-empty string"));
    }
    let boards = raw["boards"]
        .as_array()
        .ok_or_else(|| invalid("boards must be an array"))?;
    let mut ids = HashSet::new();
    let mut clean = Vec::new();
    for b in boards {
        let bid = b["id"]
            .as_str()
            .ok_or_else(|| invalid("board id is required"))?;
        if !id(bid, 1) || !ids.insert(bid) {
            return Err(invalid("invalid or duplicate board id"));
        }
        let file = b["file"]
            .as_str()
            .ok_or_else(|| invalid("board file is required"))?;
        if !file.to_lowercase().ends_with(".html")
            || file.starts_with(['/', '\\'])
            || file.as_bytes().get(1) == Some(&b':')
            || file.split(['/', '\\']).any(|s| s == "..")
        {
            return Err(invalid(
                "board file must be a relative .html path without ..",
            ));
        }
        if !b["title"].is_string()
            || !matches!(b["status"].as_str(), Some("draft" | "ready" | "approved"))
        {
            return Err(invalid("invalid board title or status"));
        }
        for n in ["x", "y", "w", "h"] {
            if b[n]
                .as_f64()
                .is_none_or(|v| !v.is_finite() || (matches!(n, "w" | "h") && v <= 0.0))
            {
                return Err(invalid(format!("{n} must be finite, dimensions positive")));
            }
        }
        for n in ["section", "variantOf"] {
            if b.get(n).is_some_and(|v| !v.is_string()) {
                return Err(invalid(format!("{n} must be a string")));
            }
        }
        if b.get("viewport")
            .is_some_and(|v| !matches!(v.as_str(), Some("phone" | "tablet" | "desktop")))
        {
            return Err(invalid("invalid viewport"));
        }
        clean.push(pick(
            b,
            &[
                "id",
                "file",
                "title",
                "x",
                "y",
                "w",
                "h",
                "section",
                "viewport",
                "status",
                "variantOf",
            ],
        ));
    }
    for b in boards {
        if let Some(v) = b["variantOf"].as_str()
            && (v == b["id"].as_str().unwrap_or_default() || !ids.contains(v))
        {
            return Err(invalid("variantOf must name a different existing board"));
        }
    }
    let mut out = pick(&raw, &["v", "name"]);
    out["boards"] = json!(clean);
    if raw.get("assets").is_some_and(|v| !v.is_string()) {
        return Err(invalid("assets must be a string"));
    }
    if raw
        .get("kind")
        .is_some_and(|v| v.as_str().is_none_or(|s| !id(s, 2)))
    {
        return Err(invalid("invalid kind"));
    }
    if let Some(sections) = raw.get("sections") {
        let rows = sections
            .as_array()
            .ok_or_else(|| invalid("sections must be an array"))?;
        let mut clean = Vec::new();
        for s in rows {
            if !s["id"].is_string() || !s["title"].is_string() {
                return Err(invalid("invalid section"));
            }
            clean.push(pick(s, &["id", "title"]));
        }
        out["sections"] = json!(clean);
    }
    for key in ["assets", "kind"] {
        if let Some(value) = raw.get(key) {
            out[key] = value.clone();
        }
    }
    if let Some(system) = raw.get("system") {
        if !system.is_object() {
            return Err(invalid("invalid system"));
        }
        for (key, max) in [("source", 1024), ("sourceHash", 128)] {
            if let Some(v) = system.get(key)
                && v.as_str().is_none_or(|s| {
                    s.is_empty()
                        || s.encode_utf16().count() > max
                        || (key == "source" && s.contains('\0'))
                })
            {
                return Err(invalid("invalid system source"));
            }
        }
        out["system"] = pick(system, &["source", "sourceHash"]);
    }
    serde_json::to_vec(&out).map_err(internal)?;
    Ok(out)
}
