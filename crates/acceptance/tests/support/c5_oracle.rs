#![allow(dead_code)]
use pacer_acceptance::Sandbox;
use std::path::{Path, PathBuf};
pub fn bun() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("bun"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("Bun is required for the TypeScript oracle"))
}
pub fn source(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
        .canonicalize()
        .unwrap()
}
pub fn ts_core(sb: &mut Sandbox) -> String {
    let source = source("src/cli.ts");
    sb.set_env(
        "PACER_CORE_ARGV",
        &serde_json::json!([bun(), source]).to_string(),
    );
    source.to_str().unwrap().into()
}
