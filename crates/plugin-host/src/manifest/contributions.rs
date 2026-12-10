//! Protocol 1.13.0 contributions (`mcpTools`, `commands`, `canvasCheck`, `agentSkill`): the field limits and
//! cross-field rules of `src/plugins/{tools,canvas-check,agent-skill}-protocol.ts`. The generated wire types
//! carry the per-field limits; this module repeats them so the refusal text and the cross-field rules match.
use serde_json::{Map, Value};
use std::collections::HashSet;

const COUNT_MAX: usize = 24;
const MCP_NAME_MAX: usize = 64;
const SCHEMA_MAX_BYTES: usize = 32 * 1024;
const SKILLS_MAX: usize = 4;
const INSTALLED_SKILL_NAME_MAX: usize = 64;
const WORKFLOW_NAME_MAX: usize = 64;

/// The plugin id grammar: 2-64 lowercase letters, digits and hyphens, starting with a letter or digit.
fn name_ok(text: &str) -> bool {
    let bytes = text.as_bytes();
    (2..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// JavaScript string length: UTF-16 code units, as zod counts.
fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn text<'a>(
    item: &'a Map<String, Value>,
    key: &str,
    min: usize,
    max: usize,
) -> Result<&'a str, String> {
    let value = item
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{key} is a string"))?;
    if !(min..=max).contains(&units(value)) {
        return Err(format!("{key} is {min}-{max} characters"));
    }
    Ok(value)
}

fn only_keys(item: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<(), String> {
    match item.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(format!("{what} has an unknown field {key}")),
        None => Ok(()),
    }
}

fn schema_object(item: &Map<String, Value>, key: &str) -> Result<(), String> {
    let value = item
        .get(key)
        .filter(|value| value.is_object())
        .ok_or_else(|| format!("{key} is an object"))?;
    if value.to_string().len() > SCHEMA_MAX_BYTES {
        return Err(format!(
            "{key} is at most {SCHEMA_MAX_BYTES} bytes serialized"
        ));
    }
    Ok(())
}

/// Workflow names: lowercase letters, digits, hyphens and underscores, 1-64 characters.
fn workflow_name_ok(text: &str) -> bool {
    let bytes = text.as_bytes();
    (1..=WORKFLOW_NAME_MAX).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

fn items<'a>(
    value: &'a Value,
    point: &str,
    max: usize,
) -> Result<Vec<&'a Map<String, Value>>, String> {
    let list = value
        .as_array()
        .ok_or_else(|| format!("contributes.{point} is a list"))?;
    if list.len() > max {
        return Err(format!("contributes.{point} has at most {max} entries"));
    }
    list.iter()
        .map(|item| {
            item.as_object()
                .ok_or_else(|| format!("contributes.{point} entries are objects"))
        })
        .collect()
}

/// How deep objects and arrays nest in a tool's inputSchema, the root object being level 1 (TS `TOOL_SCHEMA_DEPTH_MAX`).
const SCHEMA_DEPTH_MAX: usize = 100;

/// Characters that break or reorder a line an agent reads: C0, DEL and C1 controls, the line and paragraph separators,
/// and the direction marks, embeddings, overrides and isolates (TS `AGENT_UNSAFE` in tools-protocol.ts).
fn agent_text_char(c: char) -> bool {
    control_or_bidi(c) || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Keywords whose values, at any depth, are example or literal data the host cleans when it lists a tool (TS `SCHEMA_VALUE_KEYS`).
const SCHEMA_VALUE_KEYS: [&str; 5] = ["enum", "const", "default", "examples", "$comment"];
/// Keywords whose object's keys are names a plugin chose, not keywords (TS `SCHEMA_NAME_MAPS`).
const SCHEMA_NAME_MAPS: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];
/// Keyword strings the host cleans when it lists a tool (TS `SCHEMA_TEXT_KEYS`).
const SCHEMA_TEXT_KEYS: [&str; 2] = ["title", "description"];

/// What is wrong with a schema's shape, in one pass with its own stack (as TS `schemaShapeProblem`): nesting past
/// `SCHEMA_DEPTH_MAX` first; otherwise a key with an `agent_text_char`, as keys reach agents as written; otherwise
/// such a character in a string the host does not clean at listing (anything but a title, a description or a value
/// under `SCHEMA_VALUE_KEYS`); otherwise an `$async` key in any object, which makes Core's validator asynchronous.
fn schema_shape_problem(schema: &Value) -> Option<String> {
    // (node, depth, inside a value keyword, the node's keys are names)
    let mut pending = vec![(schema, 1usize, false, false)];
    // The depth wins whatever the walk meets first, as in TypeScript: the other problems are noted and the walk goes on.
    let (mut has_async, mut bad_key, mut bad_text) = (false, false, false);
    let unsafe_text = |text: &str| text.chars().any(agent_text_char);
    while let Some((node, depth, value, names)) = pending.pop() {
        if !(node.is_object() || node.is_array()) {
            continue;
        }
        if depth > SCHEMA_DEPTH_MAX {
            return Some(format!(
                "inputSchema is nested at most {SCHEMA_DEPTH_MAX} levels deep"
            ));
        }
        let entries: Vec<(Option<&str>, &Value)> = match node {
            Value::Object(map) => {
                has_async |= map.contains_key("$async");
                map.iter().map(|(k, v)| (Some(k.as_str()), v)).collect()
            }
            Value::Array(list) => list.iter().map(|v| (None, v)).collect(),
            _ => Vec::new(),
        };
        for (key, item) in entries {
            bad_key |= key.is_some_and(unsafe_text);
            let keyword = !value && !names && key.is_some();
            let in_value =
                value || (keyword && key.is_some_and(|k| SCHEMA_VALUE_KEYS.contains(&k)));
            match item {
                Value::String(text) => {
                    let cleaned =
                        in_value || (keyword && key.is_some_and(|k| SCHEMA_TEXT_KEYS.contains(&k)));
                    bad_text |= !cleaned && unsafe_text(text);
                }
                Value::Object(_) | Value::Array(_) => pending.push((
                    item,
                    depth + 1,
                    in_value,
                    keyword && key.is_some_and(|k| SCHEMA_NAME_MAPS.contains(&k)),
                )),
                _ => {}
            }
        }
    }
    if bad_key {
        return Some(
            "inputSchema property names have no control, line separator or direction characters"
                .into(),
        );
    }
    if bad_text {
        return Some("inputSchema strings other than titles, descriptions and example values have no control, line separator or direction characters".into());
    }
    has_async.then(|| "inputSchema has no $async key".into())
}

fn tools<'a>(id: &str, value: &'a Value) -> Result<HashSet<&'a str>, String> {
    let mut seen = HashSet::new();
    for item in items(value, "mcpTools", COUNT_MAX)? {
        only_keys(
            item,
            &["name", "description", "inputSchema"],
            "an mcpTools entry",
        )?;
        let name = text(item, "name", 2, 64)?;
        if !name_ok(name) {
            return Err(format!(
                "tool name {name} is 2-64 lowercase letters, digits and hyphens"
            ));
        }
        text(item, "description", 1, 1024)?;
        schema_object(item, "inputSchema")?;
        if item["inputSchema"].get("type").and_then(Value::as_str) != Some("object") {
            return Err("inputSchema is a JSON Schema whose root is type \"object\"".into());
        }
        if let Some(problem) = schema_shape_problem(&item["inputSchema"]) {
            return Err(problem);
        }
        if !seen.insert(name) {
            return Err(format!("duplicate tool name {name}"));
        }
        if format!("plugin__{id}__{name}").len() > MCP_NAME_MAX {
            return Err(format!(
                "the MCP name plugin__{id}__{name} is over {MCP_NAME_MAX} characters"
            ));
        }
    }
    Ok(seen)
}

fn commands(value: &Value) -> Result<(), String> {
    let mut seen = HashSet::new();
    for item in items(value, "commands", COUNT_MAX)? {
        only_keys(item, &["name", "summary"], "a commands entry")?;
        let name = text(item, "name", 2, 64)?;
        if !name_ok(name) {
            return Err(format!(
                "command name {name} is 2-64 lowercase letters, digits and hyphens"
            ));
        }
        text(item, "summary", 1, 256)?;
        if !seen.insert(name) {
            return Err(format!("duplicate command name {name}"));
        }
    }
    Ok(())
}

fn canvas_check(id: &str, value: &Value, tools: &HashSet<&str>) -> Result<(), String> {
    let outer = value
        .as_object()
        .ok_or_else(|| "contributes.canvasCheck is an object".to_string())?;
    only_keys(outer, &["kind"], "contributes.canvasCheck")?;
    let kind = outer
        .get("kind")
        .and_then(Value::as_object)
        .ok_or_else(|| "contributes.canvasCheck.kind is an object".to_string())?;
    only_keys(
        kind,
        &[
            "id",
            "title",
            "startWorkflow",
            "startVariants",
            "handoffTool",
        ],
        "the canvas kind",
    )?;
    if !name_ok(text(kind, "id", 1, 64)?) {
        return Err("the canvas kind id is 2-64 lowercase letters, digits and hyphens".into());
    }
    text(kind, "title", 1, 64)?;
    if kind.contains_key("startWorkflow") {
        let flow = text(kind, "startWorkflow", 1, 128)?;
        let own = flow
            .split_once('/')
            .filter(|(owner, name)| *owner == id && workflow_name_ok(name));
        if own.is_none() {
            return Err(format!(
                "startWorkflow is {id}/<workflow name>: a workflow of this plugin"
            ));
        }
    }
    if let Some(variants) = kind.get("startVariants") {
        let variants = variants
            .as_object()
            .ok_or_else(|| "startVariants is an object".to_string())?;
        for (count, flow) in variants {
            let digit = count.len() == 1 && matches!(count.as_bytes()[0], b'1'..=b'9');
            if !digit {
                return Err("startVariants is keyed by a variant count, 1 to 9".into());
            }
            let flow = flow
                .as_str()
                .filter(|flow| (1..=128).contains(&flow.chars().count()))
                .ok_or_else(|| "a startVariants workflow is 1-128 characters".to_string())?;
            let own = flow
                .split_once('/')
                .filter(|(owner, name)| *owner == id && workflow_name_ok(name));
            if own.is_none() {
                return Err(format!(
                    "a startVariants workflow is {id}/<workflow name>: a workflow of this plugin"
                ));
            }
        }
    }
    if kind.contains_key("handoffTool") {
        let tool = text(kind, "handoffTool", 1, 64)?;
        if !name_ok(tool) {
            return Err(
                "the canvas kind handoffTool is 2-64 lowercase letters, digits and hyphens".into(),
            );
        }
        if !tools.contains(tool) {
            return Err(format!(
                "handoffTool {tool} is not declared in contributes.mcpTools"
            ));
        }
    }
    Ok(())
}

/// C0, DEL and C1 controls and the bidirectional marks and overrides (`CONTROL_OR_BIDI` in the TypeScript twin).
fn control_or_bidi(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn bundle_file_ok(file: &str) -> bool {
    !file.chars().any(control_or_bidi)
        && !file.contains('\\')
        && !file.starts_with('/')
        && !file
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
}

fn agent_skill(id: &str, value: &Value) -> Result<(), String> {
    let outer = value
        .as_object()
        .ok_or_else(|| "contributes.agentSkill is an object".to_string())?;
    only_keys(outer, &["skills"], "contributes.agentSkill")?;
    let skills = items(
        outer
            .get("skills")
            .ok_or_else(|| "contributes.agentSkill.skills is a list".to_string())?,
        "agentSkill.skills",
        SKILLS_MAX,
    )?;
    if skills.is_empty() {
        return Err("contributes.agentSkill.skills has at least one skill".into());
    }
    let mut seen = HashSet::new();
    for skill in skills {
        only_keys(skill, &["name", "description", "file"], "a skill")?;
        let name = text(skill, "name", 1, 64)?;
        if !name_ok(name) {
            return Err(format!(
                "skill name {name} is 2-64 lowercase letters, digits and hyphens"
            ));
        }
        text(skill, "description", 1, 1024)?;
        if !bundle_file_ok(text(skill, "file", 1, 256)?) {
            return Err("a skill file is a path inside the plugin bundle".into());
        }
        if !seen.insert(name) {
            return Err(format!("duplicate skill name {name}"));
        }
        let installed = if name == id {
            id.to_string()
        } else {
            format!("{id}-{name}")
        };
        if installed.len() > INSTALLED_SKILL_NAME_MAX {
            return Err(format!(
                "the installed skill name {installed} is over {INSTALLED_SKILL_NAME_MAX} characters"
            ));
        }
    }
    Ok(())
}

/// Check every 1.13.0 contribution present in `contributes`.
pub(super) fn validate(id: &str, contributes: Option<&Map<String, Value>>) -> Result<(), String> {
    let Some(points) = contributes else {
        return Ok(());
    };
    let declared = match points.get("mcpTools") {
        Some(value) => tools(id, value)?,
        None => HashSet::new(),
    };
    if let Some(value) = points.get("commands") {
        commands(value)?;
    }
    if let Some(value) = points.get("canvasCheck") {
        canvas_check(id, value, &declared)?;
    }
    if let Some(value) = points.get("agentSkill") {
        agent_skill(id, value)?;
    }
    Ok(())
}
