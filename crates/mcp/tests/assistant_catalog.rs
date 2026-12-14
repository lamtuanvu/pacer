#![allow(clippy::unwrap_used)]
//! Keep the captured assistant catalog tied to the TS tool definitions at cutover.
#[test]
fn assistant_catalog_matches_the_typescript_definitions() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let result=std::process::Command::new("bun").current_dir(root).args(["-e","import {toolDefinitions} from './src/assistant/tools.ts'; console.log(JSON.stringify(toolDefinitions().map(({name,description,parameters})=>({name,description,inputSchema:parameters}))));"]).output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let actual: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let captured: serde_json::Value =
        serde_json::from_str(include_str!("../src/assistant_catalog.json")).unwrap();
    assert_eq!(actual, captured);
}
