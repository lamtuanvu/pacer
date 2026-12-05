//! Bundled native sibling inspection (`src/plugins/native-bundled.ts`).

use crate::{RegistryEnv, refusal};
use std::{path::Path, process::Command};

pub fn refusal(name: &str, env: &RegistryEnv) -> Option<String> {
    if name == "pacer-assistant-pacer"
        && let Some(path) = &env.explicit_sibling
        && path.exists()
    {
        return None;
    }
    let Some(path) = locate(name, env) else {
        return Some(refusal::sibling_missing(name));
    };
    match reported_version(&path) {
        Some(reported) if reported == env.expected_version => None,
        Some(reported) => Some(refusal::sibling_outdated(
            name,
            &reported,
            &env.expected_version,
        )),
        None => Some(refusal::sibling_outdated(
            name,
            "unknown",
            &env.expected_version,
        )),
    }
}

/// Resolved sibling executable when present and version-checked state is left to the caller.
pub(crate) fn locate(name: &str, env: &RegistryEnv) -> Option<std::path::PathBuf> {
    if let Some(path) = &env.explicit_sibling {
        return path.exists().then(|| path.clone());
    }
    let dir = env.sibling_dir.as_ref()?;
    let path = dir.join(name);
    path.exists().then_some(path)
}

fn reported_version(path: &Path) -> Option<String> {
    let output = Command::new(path).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let words: Vec<_> = text.split_whitespace().collect();
    (words.len() == 2 && words[0] == "pacer").then(|| words[1].into())
}
