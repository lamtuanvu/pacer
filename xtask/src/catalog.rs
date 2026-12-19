//! The client protocol schema bundle is derived from the op catalog (P1).
//!
//! `crates/server-ops/src/op_catalog.json` is the hand-owned source: one entry per operation with its
//! description and params JSON Schema. `docs/protocol.schema.json` is the bundle `cargo xtask gen`
//! turns into Rust, so it must be a pure function of the catalog. Nothing here reads TypeScript.
use serde_json::{Map, Value, json};
use std::{fs, path::Path};

pub const CATALOG: &str = "crates/server-ops/src/op_catalog.json";
pub const SCHEMA: &str = "docs/protocol.schema.json";
/// The client protocol version. Rust owns it; the schema file must carry exactly this value.
pub const PROTOCOL_VERSION: &str = "3.0.0";
const DRAFT: &str = "https://json-schema.org/draft/2020-12/schema";

/// `account.usage.check` becomes `AccountUsageCheck`; the bundle names it `AccountUsageCheckParams`.
pub fn def_name(op: &str) -> String {
    let mut name = String::new();
    for part in op.split(['.', '_']) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            name.extend(first.to_uppercase());
            name.push_str(chars.as_str());
        }
    }
    name.push_str("Params");
    name
}

fn rename(value: &Value, owner: &str, locals: &[&str]) -> Value {
    match value {
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| rename(v, owner, locals)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, inner)| {
                    if key == "$ref"
                        && let Some(target) = inner.as_str()
                    {
                        if let Some(local) = target.strip_prefix("#/$defs/")
                            && locals.contains(&local)
                        {
                            return (
                                key.clone(),
                                Value::String(format!("#/$defs/{owner}_{local}")),
                            );
                        }
                        if target == "#" {
                            return (key.clone(), Value::String(format!("#/$defs/{owner}")));
                        }
                    }
                    (key.clone(), rename(inner, owner, locals))
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Lift each schema's local `$defs` to the top level as `<owner>_<name>` and rewrite every `$ref`.
pub fn bundle_defs(schemas: &[(String, Value)]) -> Map<String, Value> {
    let mut out = Map::new();
    for (owner, schema) in schemas {
        let mut body = schema.as_object().cloned().unwrap_or_default();
        body.shift_remove("$schema");
        let local = body
            .shift_remove("$defs")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let names: Vec<&str> = local.keys().map(String::as_str).collect();
        out.insert(owner.clone(), rename(&Value::Object(body), owner, &names));
        for (name, def) in &local {
            out.insert(format!("{owner}_{name}"), rename(def, owner, &names));
        }
    }
    out
}

pub fn read_catalog(root: &Path) -> Result<Map<String, Value>, String> {
    let path = root.join(CATALOG);
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    match serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))? {
        Value::Object(map) => Ok(map),
        _ => Err(format!(
            "{}: expected an object keyed by op name",
            path.display()
        )),
    }
}

/// Every op needs a description and a params schema; the check names the first offender.
pub fn validate_catalog(catalog: &Map<String, Value>) -> Result<(), String> {
    let mut seen = std::collections::BTreeMap::new();
    for (op, entry) in catalog {
        if !entry.get("description").is_some_and(Value::is_string) {
            return Err(format!("catalog: op `{op}` has no description"));
        }
        if !entry.get("params").is_some_and(Value::is_object) {
            return Err(format!("catalog: op `{op}` has no params schema"));
        }
        if let Some(other) = seen.insert(def_name(op), op) {
            return Err(format!(
                "catalog: ops `{other}` and `{op}` both map to {}",
                def_name(op)
            ));
        }
    }
    Ok(())
}

/// The bundle for a catalog; `version` is the protocol version carried by the schema file.
pub fn client_schema(catalog: &Map<String, Value>, version: &Value) -> Value {
    let params: Vec<(String, Value)> = catalog
        .iter()
        .map(|(op, entry)| {
            (
                def_name(op),
                entry.get("params").cloned().unwrap_or(Value::Null),
            )
        })
        .collect();
    let mut defs = bundle_defs(&params);
    defs.insert(
        "ApiError".into(),
        json!({
            "type": "object", "required": ["code", "message"], "additionalProperties": true,
            "properties": { "code": { "type": "string" }, "message": { "type": "string" },
                "hint": { "type": "string" }, "data": {} }
        }),
    );
    defs.insert(
        "Hello".into(),
        json!({
            "type": "object", "required": ["protocol"], "additionalProperties": true,
            "properties": { "protocol": { "type": "string" },
                "pacer": { "type": "string" } }
        }),
    );
    json!({ "$schema": DRAFT, "title": "pacer client protocol", "version": version, "$defs": defs })
}

pub fn render(schema: &Value) -> Result<String, String> {
    serde_json::to_string_pretty(schema)
        .map(|s| s + "\n")
        .map_err(|e| e.to_string())
}

/// What the on-disk schema must look like, derived from the catalog and `PROTOCOL_VERSION`.
pub fn expected_schema(root: &Path) -> Result<String, String> {
    let catalog = read_catalog(root)?;
    validate_catalog(&catalog)?;
    render(&client_schema(
        &catalog,
        &Value::String(PROTOCOL_VERSION.into()),
    ))
}

/// Ops (or extra definitions) whose bundle definitions differ between `expected` and `actual`.
pub fn drift(catalog: &Map<String, Value>, expected: &Value, actual: &Value) -> Vec<String> {
    let (want, have) = (expected.get("$defs"), actual.get("$defs"));
    let empty = Map::new();
    let want = want.and_then(Value::as_object).unwrap_or(&empty);
    let have = have.and_then(Value::as_object).unwrap_or(&empty);
    let mut problems = Vec::new();
    for op in catalog.keys() {
        let owner = def_name(op);
        let prefix = format!("{owner}_");
        let keys = |m: &Map<String, Value>| {
            m.keys()
                .filter(|k| **k == owner || k.starts_with(&prefix))
                .cloned()
                .collect::<Vec<_>>()
        };
        if !have.contains_key(&owner) {
            problems.push(format!("op `{op}` has no schema definition `{owner}`"));
        } else if keys(want).iter().any(|k| want.get(k) != have.get(k)) || keys(want) != keys(have)
        {
            problems.push(format!(
                "op `{op}` params differ from schema definition `{owner}`"
            ));
        }
    }
    let known: Vec<String> = catalog.keys().map(|op| def_name(op)).collect();
    for key in have.keys() {
        let owned = known
            .iter()
            .any(|owner| key == owner || key.starts_with(&format!("{owner}_")));
        if !owned && !want.contains_key(key) {
            problems.push(format!(
                "schema definition `{key}` has no op in the catalog"
            ));
        }
    }
    problems
}

/// Rewrites the schema from the catalog; in check mode a stale schema is an error naming the ops or definitions.
pub fn run(root: &Path, check: bool) -> Result<(), String> {
    let catalog = read_catalog(root)?;
    let wanted = expected_schema(root)?;
    let path = root.join(SCHEMA);
    let current = fs::read_to_string(&path).ok();
    if current.as_deref() == Some(wanted.as_str()) {
        return Ok(());
    }
    if !check {
        return fs::write(&path, wanted).map_err(|e| format!("{}: {e}", path.display()));
    }
    let expected: Value = serde_json::from_str(&wanted).map_err(|e| e.to_string())?;
    let actual: Value = current
        .as_deref()
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or(Value::Null);
    let mut problems = drift(&catalog, &expected, &actual);
    for key in ["title", "version", "$schema"] {
        if expected.get(key) != actual.get(key) {
            problems.push(format!(
                "`{key}` differs (expected {})",
                expected.get(key).unwrap_or(&Value::Null)
            ));
        }
    }
    for name in ["ApiError", "Hello"] {
        if expected["$defs"].get(name) != actual["$defs"].get(name) {
            problems.push(format!("definition `{name}` differs from its Rust source"));
        }
    }
    if problems.is_empty() {
        problems.push(format!(
            "{SCHEMA} differs from the catalog in formatting only"
        ));
    }
    Err(format!(
        "stale: {SCHEMA} does not match {CATALOG}\n  {}\nrun: cargo xtask gen",
        problems.join("\n  ")
    ))
}

/// The Rust stdio `hello` inventory the service answers and `pacer api call` checks ops against.
pub const HELLO: &str = "crates/core-stdio/src/stdio_hello.json";

/// `stdio_hello.json` lists exactly the catalog's operations, sorted: a catalog operation missing
/// from it is unreachable through `api call` and `api list`. Generate mode rewrites the list;
/// `--check` fails when it is stale.
pub fn run_hello(root: &Path, check: bool) -> Result<(), String> {
    let catalog: Value = serde_json::from_str(
        &fs::read_to_string(root.join(CATALOG)).map_err(|e| format!("{CATALOG}: {e}"))?,
    )
    .map_err(|e| format!("{CATALOG}: {e}"))?;
    let mut ops: Vec<&String> = catalog
        .as_object()
        .ok_or("catalog is not an object")?
        .keys()
        .collect();
    ops.sort();
    let path = root.join(HELLO);
    let text = fs::read_to_string(&path).map_err(|e| format!("{HELLO}: {e}"))?;
    let mut hello: Value = serde_json::from_str(&text).map_err(|e| format!("{HELLO}: {e}"))?;
    hello["v3"]["ops"] = json!(ops);
    let wanted = serde_json::to_string_pretty(&hello).map_err(|e| e.to_string())? + "\n";
    if wanted == text {
        return Ok(());
    }
    if check {
        let have: Vec<String> = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v["v3"]["ops"].as_array().map(|a| {
                    a.iter()
                        .filter_map(|o| o.as_str().map(str::to_owned))
                        .collect()
                })
            })
            .unwrap_or_default();
        let missing: Vec<&&String> = ops.iter().filter(|o| !have.contains(**o)).collect();
        let extra: Vec<&String> = have.iter().filter(|h| !ops.contains(h)).collect();
        return Err(format!(
            "{HELLO} is stale: missing {missing:?}, extra {extra:?}\nrun: cargo xtask gen"
        ));
    }
    fs::write(&path, wanted).map_err(|e| format!("{HELLO}: {e}"))
}
