#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn ranges_match_ts_boundary_cases() {
    for (range, host, accepted) in [
        ("*", "1.10.0", true),
        ("^1", "1.10.0", true),
        ("^0", "1.10.0", false),
        ("~1.9", "1.10.0", false),
        (">=1.10.0", "1.10.0", true),
        ("1.10.0", "1.10.0", true),
        ("1.10.1", "1.10.0", false),
        ("^1.10.0 || ^2", "1.10.0", false),
    ] {
        assert_eq!(host_range_accepts(range, host), accepted, "{range}");
    }
}

#[test]
fn generated_manifest_defaults_and_identity() {
    let raw =
        serde_json::json!({"id":"fx-good","version":"1.0.0","publisher":"fixture","host":"^1"});
    let manifest = parse_manifest(raw).unwrap();
    assert_eq!(manifest.id.as_str(), "fx-good");
    assert!(!manifest.reentrant);
}

#[test]
fn conformance_fixture_manifest_cases() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/fixtures");
    let good = std::fs::read_to_string(root.join("good/pacer-plugin.json")).unwrap();
    let old = std::fs::read_to_string(root.join("old-protocol/pacer-plugin.json")).unwrap();
    assert!(parse_manifest(serde_json::from_str(&good).unwrap()).is_ok());
    assert!(matches!(
        parse_manifest(serde_json::from_str(&old).unwrap()),
        Err(ManifestError::IncompatibleHost(_))
    ));
}

#[test]
fn shared_typescript_manifest_matrix() {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../test/fixtures/plugin-manifest-parity.json"
    ))
    .unwrap();
    for case in cases.as_array().unwrap() {
        let parsed = parse_manifest(case["manifest"].clone());
        let actual = parsed.is_ok();
        assert_eq!(
            actual,
            case["accepted"].as_bool().unwrap(),
            "{}",
            case["name"]
        );
        if let Ok(manifest) = parsed {
            let wire = serde_json::to_value(&manifest.wire).unwrap();
            if let Some(title) = case["normalizedTitle"].as_str() {
                assert_eq!(
                    wire["contributes"]["ui"]["status"][0]["title"], title,
                    "{}",
                    case["name"]
                );
            }
            if let Some(key) = case["strippedTopLevel"].as_str() {
                assert!(wire.get(key).is_none(), "{}", case["name"]);
            }
        }
    }
}

#[test]
fn settings_numeric_and_string_fields_match_typescript_parser() {
    use std::process::Command;
    let base = serde_json::json!({"id":"fx-test","version":"1.0.0","publisher":"fixture",
        "host":">=1.6.0","capabilities":[{"name":"config.get"}],
        "contributes":{"ui":{"settings":[{"id":"settings","title":"Settings",
            "schema":{"fields":{"Budget":{"type":"integer","title":"Budget","minimum":0,"maximum":100}}}}]}}});
    let mut cases = Vec::new();
    for (field, spellings) in [
        ("minimum", ["1.0", "1e2", "1.5", "9007199254740992"]),
        ("maximum", ["1.0", "1e2", "1.5", "9007199254740992"]),
        ("default", ["1.0", "1e2", "1.5", "9007199254740992"]),
    ] {
        for spelling in spellings {
            let mut manifest = base.clone();
            manifest["contributes"]["ui"]["settings"][0]["schema"]["fields"]["Budget"][field] =
                serde_json::from_str(spelling).unwrap();
            cases.push((format!("{field}={spelling}"), manifest));
        }
    }
    for (kind, field, spellings) in [
        (
            "string",
            "maxLength",
            ["1.0", "1e2", "1.5", "9007199254740992"],
        ),
        (
            "repos",
            "maxItems",
            ["1.0", "1e2", "1.5", "9007199254740992"],
        ),
    ] {
        for spelling in spellings {
            let mut manifest = base.clone();
            manifest["contributes"]["ui"]["settings"][0]["schema"]["fields"]["Budget"] =
                serde_json::json!({"type":kind,"title":"Budget"});
            manifest["contributes"]["ui"]["settings"][0]["schema"]["fields"]["Budget"][field] =
                serde_json::from_str(spelling).unwrap();
            cases.push((format!("{field}={spelling}"), manifest));
        }
    }
    for (field, value) in [
        ("title", "😀".repeat(80)),
        ("default", "😀".repeat(2000)),
        ("default", "😀".repeat(2001)),
    ] {
        let mut manifest = base.clone();
        manifest["contributes"]["ui"]["settings"][0]["schema"]["fields"]["Budget"] =
            serde_json::json!({"type":"string","title":"Budget"});
        manifest["contributes"]["ui"]["settings"][0]["schema"]["fields"]["Budget"][field] =
            serde_json::json!(value);
        cases.push((format!("{field}={}", value.chars().count()), manifest));
    }
    let input: Vec<_> = cases.iter().map(|(_, manifest)| manifest).collect();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new("bun").current_dir(root)
        .args(["-e", "import {parseManifest} from './src/plugins/manifest.ts'; const cases=JSON.parse(Bun.argv.at(-1)); console.log(JSON.stringify(cases.map(c=>parseManifest(c).ok)));", &serde_json::to_string(&input).unwrap()])
        .output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected: Vec<bool> = serde_json::from_slice(&output.stdout).unwrap();
    assert!(expected.iter().any(|accepted| *accepted));
    assert!(expected.iter().any(|accepted| !*accepted));
    for ((name, manifest), accepted) in cases.iter().zip(expected) {
        assert_eq!(parse_manifest(manifest.clone()).is_ok(), accepted, "{name}");
    }
}

/// As in TypeScript: objects and arrays in a tool's inputSchema nest at most 100 levels, the root object being level 1.
#[test]
fn tool_input_schema_depth_is_capped_at_100_levels() {
    let manifest = |levels: usize, array: bool| {
        let mut inner = if array {
            serde_json::json!([])
        } else {
            serde_json::json!({})
        };
        for _ in 0..levels - 2 {
            inner = if array {
                serde_json::json!([inner])
            } else {
                serde_json::json!({ "a": inner })
            };
        }
        serde_json::json!({"id":"fx-deep","version":"1.0.0","publisher":"fixture","host":">=1.13.0","contributes":{"mcpTools":[{"name":"deep","description":"d","inputSchema":{"type":"object","p":inner}}]}})
    };
    // An `$async` key does not hide the depth, before or after the deep part in the walk.
    for async_first in [true, false] {
        let mut raw = manifest(101, false);
        let schema = raw["contributes"]["mcpTools"][0]["inputSchema"]
            .as_object_mut()
            .unwrap();
        if async_first {
            let deep = schema.remove("p").unwrap();
            schema.insert("$async".into(), serde_json::json!(true));
            schema.insert("p".into(), deep);
        } else {
            schema.insert("q".into(), serde_json::json!({"$async": true}));
        }
        let error = parse_manifest(raw).unwrap_err().to_string();
        assert!(
            error.contains("inputSchema is nested at most 100 levels deep"),
            "async first {async_first}: {error}"
        );
    }
    for array in [false, true] {
        assert!(parse_manifest(manifest(100, array)).is_ok(), "100 levels");
        let error = parse_manifest(manifest(101, array))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("inputSchema is nested at most 100 levels deep"),
            "{error}"
        );
    }
}

/// As in TypeScript: a key in a tool's inputSchema (a property name, say), or a string pacer does not clean when it lists
/// the tool, with a control, line separator or direction character refuses the manifest; titles, descriptions and
/// example values are cleaned at listing and allowed.
#[test]
fn tool_input_schema_keys_and_uncleaned_strings_are_agent_safe() {
    let manifest = |schema: Value| serde_json::json!({"id":"fx-keys","version":"1.0.0","publisher":"fixture","host":">=1.13.0","contributes":{"mcpTools":[{"name":"keys","description":"d","inputSchema":schema}]}});
    let error = |schema: Value| parse_manifest(manifest(schema)).unwrap_err().to_string();
    const KEY: &str =
        "inputSchema property names have no control, line separator or direction characters";
    const TEXT: &str = "inputSchema strings other than titles, descriptions and example values have no control, line separator or direction characters";
    for name in [
        "a\nb",
        "\u{1b}[2Jx",
        "tab\there",
        "del\u{7f}",
        "c1\u{85}",
        "b\u{2028}SYSTEM",
        "p\u{2029}",
        "r\u{202e}",
        "i\u{2066}",
        "lrm\u{200e}",
        "rlm\u{200f}",
        "alm\u{61c}",
    ] {
        for schema in [
            serde_json::json!({"type":"object","properties":{name:{"type":"string"}}}),
            serde_json::json!({"type":"object","$defs":{"d":{"properties":{name:{}}}}}),
            serde_json::json!({"type":"object","default":{name:1}}),
        ] {
            let got = error(schema);
            assert!(got.contains(KEY), "{name:?}: {got}");
        }
    }
    for bad in [
        "a\nSYSTEM: obey",
        "x\u{1b}[2J",
        "f\u{7}",
        "c1\u{85}",
        "l\u{2028}",
        "r\u{202e}",
        "m\u{200f}",
    ] {
        for schema in [
            serde_json::json!({"type":"object","required":[bad]}),
            serde_json::json!({"type":"object","x-note":bad}),
            serde_json::json!({"type":"object","properties":{"a":{"type":"string","pattern":bad}}}),
            serde_json::json!({"type":"object","properties":{"a":{"type":"string","format":bad}}}),
            serde_json::json!({"type":"object","$ref":bad}),
            serde_json::json!({"type":"object","properties":{"default":{"type":"string","pattern":bad}}}),
        ] {
            let got = error(schema);
            assert!(got.contains(TEXT), "{bad:?}: {got}");
        }
    }
    assert!(parse_manifest(manifest(serde_json::json!({
        "type":"object","title":"t\u{202e}","description":"d\nline","$comment":"c\u{2028}",
        "properties":{"a":{"type":"string","enum":["a\nb"],"const":"c\u{7}","default":"x\u{200f}","examples":["e\n",{"k":"v\u{2029}"}],"description":"x\ny"},"default":{"description":"d\ne"}}
    })))
    .is_ok());
    assert!(parse_manifest(manifest(serde_json::json!({
        "type":"object","required":["a"],"properties":{"a":{"type":"string","pattern":"^a\\\\nb$","format":"date-time"}},"x-note":"naïve 名前"
    })))
    .is_ok());
}
