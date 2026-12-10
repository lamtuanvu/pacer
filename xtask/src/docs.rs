//! `cargo xtask docs`: render the protocol documents from templates and neutral data (P1).
//!
//! Prose lives in `docs/templates/*.md.tmpl`; the JSON blocks and the operation list come from
//! `op_catalog.json`, `docs/plugin-protocol.schema.json` and the two data files next to the
//! templates. Nothing reads TypeScript.
use serde_json::{Map, Value};
use std::{fs, path::Path};

const DRAFT: &str = "https://json-schema.org/draft/2020-12/schema";

pub const OUTPUTS: [(&str, &str); 3] = [
    ("docs/templates/protocol.md.tmpl", "docs/protocol.md"),
    ("docs/templates/protocol-v2.md.tmpl", "docs/protocol-v2.md"),
    (
        "docs/templates/plugin-protocol.md.tmpl",
        "docs/plugin-protocol.md",
    ),
];

fn read_json(root: &Path, rel: &str) -> Result<Value, String> {
    let path = root.join(rel);
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn pretty(value: &Value) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|e| e.to_string())
}

/// Every operation: heading, description and its params schema, in catalog order.
fn operations(ops: &Map<String, Value>) -> Result<String, String> {
    let mut out = String::new();
    for (name, def) in ops {
        let description = def
            .get("description")
            .and_then(Value::as_str)
            .ok_or(format!("op `{name}` has no description"))?;
        let params = def
            .get("params")
            .ok_or(format!("op `{name}` has no params"))?;
        out.push_str(&format!(
            "### `{name}`\n\n{description}\n\nParams JSON Schema:\n\n```json\n{}\n```\n\n",
            pretty(params)?
        ));
    }
    Ok(out)
}

fn rename_back(value: &Value, owner: &str, locals: &[&str]) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| rename_back(v, owner, locals))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    if k == "$ref"
                        && let Some(target) = v.as_str().and_then(|t| t.strip_prefix("#/$defs/"))
                    {
                        if target == owner {
                            return (k.clone(), Value::String("#".into()));
                        }
                        if let Some(local) = target.strip_prefix(&format!("{owner}_"))
                            && locals.contains(&local)
                        {
                            return (k.clone(), Value::String(format!("#/$defs/{local}")));
                        }
                    }
                    (k.clone(), rename_back(v, owner, locals))
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Undo the bundling for one owner: its own schema with its local `$defs` restored.
pub fn standalone(defs: &Map<String, Value>, owner: &str) -> Result<Value, String> {
    let body = defs
        .get(owner)
        .ok_or(format!("plugin schema has no definition `{owner}`"))?;
    let prefix = format!("{owner}_");
    let locals: Vec<&str> = defs
        .keys()
        .filter_map(|k| k.strip_prefix(&prefix))
        .collect();
    let mut out = Map::new();
    out.insert("$schema".into(), Value::String(DRAFT.into()));
    if let Value::Object(map) = rename_back(body, owner, &locals) {
        out.extend(map);
    }
    if !locals.is_empty() {
        let local_defs: Map<String, Value> = locals
            .iter()
            .filter_map(|l| {
                defs.get(&format!("{prefix}{l}"))
                    .map(|d| ((*l).to_string(), rename_back(d, owner, &locals)))
            })
            .collect();
        out.insert("$defs".into(), Value::Object(local_defs));
    }
    Ok(Value::Object(out))
}

/// Version numbers the templates take by name, so a bump is one edit in `catalog.rs` or the
/// plugin schema file, never in prose.
struct Vars {
    plugin_version: String,
}

impl Vars {
    fn apply(&self, line: &str) -> String {
        [
            ("{{protocol_version}}", crate::catalog::PROTOCOL_VERSION),
            ("{{previous_version}}", crate::catalog::PREVIOUS_VERSION),
            ("{{v2_removal_release}}", crate::catalog::V2_REMOVAL_RELEASE),
            ("{{plugin_version}}", self.plugin_version.as_str()),
        ]
        .iter()
        .fold(line.to_string(), |text, (name, value)| {
            text.replace(name, value)
        })
    }
}

fn render_template(
    template: &str,
    vars: &Vars,
    ops: Option<&Map<String, Value>>,
    plugin: Option<(&Map<String, Value>, &Value)>,
) -> Result<String, String> {
    let mut out = String::with_capacity(template.len() * 2);
    for line in template.split_inclusive('\n') {
        let directive = line.trim_end_matches('\n');
        let Some(inner) = directive
            .strip_prefix("{{")
            .and_then(|d| d.strip_suffix("}}"))
        else {
            let text = vars.apply(line);
            if let Some(at) = text.find("{{") {
                let rest = &text[at..];
                return Err(format!(
                    "template has an unknown placeholder: {}",
                    rest.split("}}").next().unwrap_or(rest)
                ));
            }
            out.push_str(&text);
            continue;
        };
        let nl = &line[directive.len()..];
        if inner == "operations" {
            out.push_str(&operations(
                ops.ok_or("template uses {{operations}} without an operation list")?,
            )?);
            continue;
        }
        let (defs, ui) =
            plugin.ok_or_else(|| format!("template uses {{{{{inner}}}}} without plugin data"))?;
        let value = match inner.split_once(' ') {
            Some(("json", key)) => standalone(defs, key)?,
            Some(("ui", key)) => ui
                .get(key)
                .cloned()
                .ok_or(format!("no UI schema `{key}`"))?,
            _ => return Err(format!("unknown template directive `{inner}`")),
        };
        out.push_str(&pretty(&value)?);
        out.push_str(nl);
    }
    Ok(out)
}

/// The rendered text of each output, in `OUTPUTS` order.
pub fn render_all(root: &Path) -> Result<Vec<String>, String> {
    let read = |rel: &str| fs::read_to_string(root.join(rel)).map_err(|e| format!("{rel}: {e}"));
    let v3 = crate::catalog::read_catalog(root)?;
    let v2 = match read_json(root, "docs/templates/protocol-v2.ops.json")? {
        Value::Object(map) => map,
        _ => return Err("protocol-v2.ops.json: expected an object".into()),
    };
    let schema = read_json(root, crate::plugin_schema::SCHEMA)?;
    let defs = schema
        .get("$defs")
        .and_then(Value::as_object)
        .ok_or("plugin schema has no $defs")?;
    let ui = read_json(root, "docs/templates/plugin-ui.schemas.json")?;
    let vars = Vars {
        plugin_version: schema
            .get("version")
            .and_then(Value::as_str)
            .ok_or("plugin schema has no version")?
            .to_string(),
    };
    Ok(vec![
        render_template(&read(OUTPUTS[0].0)?, &vars, Some(&v3), None)?,
        render_template(&read(OUTPUTS[1].0)?, &vars, Some(&v2), None)?,
        render_template(&read(OUTPUTS[2].0)?, &vars, None, Some((defs, &ui)))?,
    ])
}

pub fn run(root: &Path, check: bool) -> Result<(), String> {
    let rendered = render_all(root)?;
    let mut stale = Vec::new();
    for ((_, out), text) in OUTPUTS.iter().zip(rendered) {
        let path = root.join(out);
        if check {
            if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
                stale.push((*out).to_string());
            }
        } else {
            fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    if stale.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "stale: {}\nrun: cargo xtask docs",
            stale.join(", ")
        ))
    }
}
