//! Port of `src/session/host.ts:38-42` (`sessionSecrets`).
use std::{fs, path::Path};

pub fn session_secrets<'a, K, V, I>(env: I, home: &Path) -> Vec<String>
where
    K: AsRef<str> + 'a,
    V: AsRef<str> + 'a,
    I: IntoIterator<Item = (K, V)>,
{
    let mut values: Vec<String> = env
        .into_iter()
        .filter(|(name, _)| name.as_ref().starts_with("PACER_KEY_"))
        .map(|(_, value)| value.as_ref().to_owned())
        .collect();
    if let Ok(entries) = fs::read_dir(home.join("secrets")) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().ends_with(".key")
                && let Ok(text) = fs::read_to_string(entry.path())
            {
                values.push(text);
            }
        }
    }
    values
}
