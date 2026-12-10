#![allow(clippy::unwrap_used, clippy::expect_used)]
use serde_json::{Value, json};
use std::path::Path;
use xtask::{docs, plugin_schema};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

#[test]
fn committed_docs_match_the_templates_and_rendering_is_stable() {
    docs::run(root(), true).unwrap();
    assert_eq!(
        docs::render_all(root()).unwrap(),
        docs::render_all(root()).unwrap()
    );
}

#[test]
fn standalone_restores_local_definitions_and_self_references() {
    let defs = json!({
        "m": {"properties": {"a": {"$ref": "#/$defs/m___schema0"}, "b": {"$ref": "#/$defs/m"}}},
        "m___schema0": {"type": "string"},
        "mx": {"type": "number"}
    });
    let out = docs::standalone(defs.as_object().unwrap(), "m").unwrap();
    assert_eq!(out["properties"]["a"]["$ref"], "#/$defs/__schema0");
    assert_eq!(out["properties"]["b"]["$ref"], "#");
    assert_eq!(out["$defs"]["__schema0"]["type"], "string");
    assert!(out["$defs"].get("x").is_none());
    assert_eq!(out.as_object().unwrap().keys().next().unwrap(), "$schema");
}

fn sound() -> Value {
    json!({"title": "pacer plugin protocol 1.2.3", "version": "1.2.3", "$defs": {
        "hello.params": {"type": "object"}, "hello.result": {"$ref": "#/$defs/hello.params"}}})
}

#[test]
fn plugin_schema_validator_accepts_the_real_file_and_names_each_defect() {
    plugin_schema::check(root()).unwrap();
    assert!(plugin_schema::problems(&sound()).is_empty());
    let mut bad = sound();
    bad["version"] = json!("1.2");
    bad["$defs"]["hello.result"] = json!({"$ref": "#/$defs/nope"});
    bad["$defs"]["x.params"] = json!({"$schema": "s"});
    let found = plugin_schema::problems(&bad).join("\n");
    for needle in [
        "not major.minor.patch",
        "does not name version",
        "unresolved $ref `#/$defs/nope`",
        "method `x` has params but no result",
        "carries its own $schema",
    ] {
        assert!(found.contains(needle), "{needle} missing from {found}");
    }
}

#[test]
fn templates_take_version_numbers_from_their_sources() {
    let read = |rel: &str| std::fs::read_to_string(root().join(rel)).unwrap();
    let rendered = docs::render_all(root()).unwrap();
    let v = xtask::catalog::PROTOCOL_VERSION;
    assert!(rendered[0].contains(&format!("The protocol version is `{v}`")));
    assert!(rendered[0].contains(&format!(
        "previous: \"{}\"",
        xtask::catalog::PREVIOUS_VERSION
    )));
    assert!(rendered[1].contains(&format!(
        "The protocol version is `{}`",
        xtask::catalog::PREVIOUS_VERSION
    )));
    let plugin: Value = serde_json::from_str(&read("docs/plugin-protocol.schema.json")).unwrap();
    assert!(rendered[2].starts_with(&format!(
        "# Plugin protocol v{}",
        plugin["version"].as_str().unwrap()
    )));
    // The prose never repeats a version number that has a source: only placeholders.
    for (tmpl, _) in docs::OUTPUTS {
        let text = read(tmpl);
        for literal in [
            v,
            xtask::catalog::PREVIOUS_VERSION,
            xtask::catalog::V2_REMOVAL_RELEASE,
        ] {
            assert!(!text.contains(literal), "{tmpl} hardcodes {literal}");
        }
        assert!(!text.contains(&format!("v{}", plugin["version"].as_str().unwrap())));
    }
}
