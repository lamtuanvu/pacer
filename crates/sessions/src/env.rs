//! Port of `src/session/environment.ts:1-9` (`nativeTerminalEnv`).
use std::collections::BTreeMap;

pub fn native_terminal_env<'a, K, V, I>(base: I, keep: &[String]) -> BTreeMap<String, String>
where
    K: AsRef<str> + 'a,
    V: AsRef<str> + 'a,
    I: IntoIterator<Item = (K, V)>,
{
    let mut env: BTreeMap<String, String> = base
        .into_iter()
        .map(|(k, v)| (k.as_ref().to_owned(), v.as_ref().to_owned()))
        .collect();
    env.insert("TERM".to_owned(), "xterm-256color".to_owned());
    env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
    if !keep.iter().any(|k| k == "NO_COLOR") {
        env.remove("NO_COLOR");
    }
    if !keep.iter().any(|k| k == "FORCE_COLOR") {
        env.remove("FORCE_COLOR");
    }
    env
}
