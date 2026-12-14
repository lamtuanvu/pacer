use std::{env, fs, path::PathBuf};

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    println!("cargo:rerun-if-env-changed=PACER_BUILD_VERSION");
    let package = root.join("package.json");
    println!("cargo:rerun-if-changed={}", package.display());
    let package_version = fs::read_to_string(&package)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.get("version")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| env::var("CARGO_PKG_VERSION").unwrap_or_default());
    // The TypeScript core reports package.json's version in hello; so does the Rust proxy.
    println!("cargo:rustc-env=PACER_PACKAGE_VERSION={package_version}");
    let version = std::env::var("PACER_BUILD_VERSION").unwrap_or(package_version);
    println!("cargo:rustc-env=PACER_BUILD_VERSION={version}");
}
