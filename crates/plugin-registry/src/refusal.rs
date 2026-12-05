//! Refusal texts aligned with `src/plugins/registry.ts` refresh.

pub fn manifest_id_mismatch(manifest_id: &str, folder: &str) -> String {
    format!("manifest id {manifest_id} does not match folder {folder}")
}

pub fn invalid_folder_name(folder: &str) -> String {
    format!("invalid folder name {folder}")
}

pub const ENTRY_ESCAPES: &str = "entry must be a relative path inside the plugin folder";

pub const INSTALLED_ASSISTANT: &str =
    "only bundled plugins may serve the assistant extension point until installed plugins are sandboxed";

pub const INSTALLED_HOST_RUNNER: &str =
    "only the bundled pacer-ssh and pacer-remote-caller plugins may serve the hostRunner and remoteCaller extension points";

pub fn host_range(host: &str, served: &str) -> String {
    format!("needs host {host}; this pacer serves {served}")
}

pub fn sibling_missing(name: &str) -> String {
    format!("native executable {name} is not installed next to pacer-core")
}

pub fn sibling_outdated(name: &str, reported: &str, expected: &str) -> String {
    format!("native executable {name} is outdated (reports {reported}, pacer is {expected})")
}