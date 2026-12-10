#![allow(clippy::unwrap_used, clippy::expect_used)]
use serde_json::{Value, json};
use std::{fs, path::Path};
use xtask::{catalog, ts_types};

fn write(root: &Path, catalog_json: &Value) {
    let c = root.join(catalog::CATALOG);
    fs::create_dir_all(c.parent().unwrap()).unwrap();
    fs::write(&c, serde_json::to_string_pretty(catalog_json).unwrap()).unwrap();
    let s = root.join(catalog::SCHEMA);
    fs::create_dir_all(s.parent().unwrap()).unwrap();
    fs::write(&s, "{}").unwrap();
}

fn sample() -> Value {
    json!({
        "task.get": {"description": "d", "params": {"$schema": "x", "type": "object",
            "properties": {"id": {"type": "string"}}, "required": ["id"]}},
        "task.plan": {"description": "d", "params": {"$schema": "x", "$defs": {"__schema0": {"type": "string"}},
            "type": "object", "properties": {"a": {"$ref": "#/$defs/__schema0"}, "b": {"$ref": "#"}}}}
    })
}

#[test]
fn derives_schema_and_check_passes_then_names_the_op_that_drifted() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), &sample());
    catalog::run(d.path(), false).unwrap();
    catalog::run(d.path(), true).unwrap();
    let schema: Value =
        serde_json::from_str(&fs::read_to_string(d.path().join(catalog::SCHEMA)).unwrap()).unwrap();
    assert_eq!(schema["version"], catalog::PROTOCOL_VERSION);
    let defs = &schema["$defs"];
    assert!(defs["TaskGetParams"].get("$schema").is_none());
    assert_eq!(
        defs["TaskPlanParams"]["properties"]["a"]["$ref"],
        "#/$defs/TaskPlanParams___schema0"
    );
    assert_eq!(
        defs["TaskPlanParams"]["properties"]["b"]["$ref"],
        "#/$defs/TaskPlanParams"
    );
    assert!(defs["TaskPlanParams___schema0"].is_object() && defs["ApiError"].is_object());

    let mut edited = sample();
    edited["task.get"]["params"]["properties"]["id"]["type"] = json!("number");
    let c = d.path().join(catalog::CATALOG);
    fs::write(&c, serde_json::to_string_pretty(&edited).unwrap()).unwrap();
    let err = catalog::run(d.path(), true).unwrap_err();
    assert!(err.contains("op `task.get` params differ"), "{err}");
    assert!(!err.contains("task.plan"), "{err}");
}

#[test]
fn schema_def_without_catalog_op_and_op_without_def_are_named() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), &sample());
    catalog::run(d.path(), false).unwrap();
    let mut with_extra = sample();
    with_extra["task.new"] = json!({"description": "d", "params": {"type": "object"}});
    fs::write(d.path().join(catalog::CATALOG), with_extra.to_string()).unwrap();
    let err = catalog::run(d.path(), true).unwrap_err();
    assert!(
        err.contains("op `task.new` has no schema definition `TaskNewParams`"),
        "{err}"
    );

    let mut fewer = sample();
    fewer.as_object_mut().unwrap().remove("task.plan");
    fs::write(d.path().join(catalog::CATALOG), fewer.to_string()).unwrap();
    let err = catalog::run(d.path(), true).unwrap_err();
    assert!(
        err.contains("`TaskPlanParams` has no op in the catalog"),
        "{err}"
    );
}

#[test]
fn rejects_catalog_entries_without_description_or_params() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), &json!({"a.b": {"params": {}}}));
    assert!(
        catalog::run(d.path(), true)
            .unwrap_err()
            .contains("`a.b` has no description")
    );
    write(d.path(), &json!({"a.b": {"description": "x"}}));
    assert!(
        catalog::run(d.path(), true)
            .unwrap_err()
            .contains("`a.b` has no params")
    );
}

#[test]
fn typescript_types_come_from_the_schema_alone() {
    let schema = json!({"$defs": {
        "TaskGetParams": {"type": "object", "properties": {"id": {"type": "string"},
            "kind": {"enum": ["a", "b"]}, "n": {"type": ["integer", "null"]},
            "tags": {"type": "array", "items": {"$ref": "#/$defs/Tag"}}},
            "required": ["id"], "additionalProperties": false},
        "Tag": {"anyOf": [{"const": "x"}, {"type": "string", "pattern": "^y"}]}
    }});
    let out = ts_types::render(&schema).unwrap();
    assert!(out.starts_with(ts_types::HEADER));
    assert!(out.contains("id: string;"), "{out}");
    assert!(out.contains("kind?: \"a\" | \"b\";"), "{out}");
    assert!(out.contains("n?: number | null;"), "{out}");
    assert!(out.contains("tags?: Array<Tag>;"), "{out}");
    assert!(out.contains("export type Tag = \"x\" | string;"), "{out}");
    assert_eq!(out, ts_types::render(&schema).unwrap());
}

#[test]
fn committed_catalog_derives_the_committed_schema_without_bun() {
    // The real tree: byte-identical, and nothing here shells out to bun or reads src/.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    catalog::run(root, true).unwrap();
}

#[test]
fn typescript_generator_refuses_what_it_cannot_express() {
    for (def, needle) in [
        (
            json!({"not": {"type": "string"}}),
            "unsupported keyword `not`",
        ),
        (
            json!({"type": "array", "prefixItems": [{"type": "string"}]}),
            "prefixItems",
        ),
        (
            json!({"type": "object", "properties": {}, "required": ["x"]}),
            "required key `x`",
        ),
        (
            json!({"allOf": [{"type": "string"}], "type": "string"}),
            "allOf",
        ),
    ] {
        let err = ts_types::render(&json!({"$defs": {"D": def}})).unwrap_err();
        assert!(err.starts_with("D: ") && err.contains(needle), "{err}");
    }
}

#[test]
fn version_edit_and_hello_edit_are_named_not_blessed() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), &sample());
    catalog::run(d.path(), false).unwrap();
    let path = d.path().join(catalog::SCHEMA);
    let good = fs::read_to_string(&path).unwrap();
    assert!(good.contains(&format!("\"version\": \"{}\"", catalog::PROTOCOL_VERSION)));
    fs::write(&path, good.replace(catalog::PROTOCOL_VERSION, "9.9.9")).unwrap();
    assert!(
        catalog::run(d.path(), true)
            .unwrap_err()
            .contains("`version` differs")
    );
    fs::write(&path, good.replace("\"hint\"", "\"hint2\"")).unwrap();
    assert!(
        catalog::run(d.path(), true)
            .unwrap_err()
            .contains("definition `ApiError` differs")
    );
}
