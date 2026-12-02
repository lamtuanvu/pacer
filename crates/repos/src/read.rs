//! The registry files as `src/core/repos.ts` reads them: `readJson` (`JSON.parse` of the lossy
//! UTF-8 text, `null` on any read or parse failure) and the object spread of `registry()` and
//! `aliases()`, kept in the quoted representation of `pacer-js-json`. Unusual registries are
//! answered natively (maintainer decision Q3/Q4): malformed entries and relative aliases are
//! ignored, throwing or NaN `lastUsed` values sort last, lone surrogates keep their UTF-16
//! units, and files that are too deep, special or unreadable read as `{}`.
#[cfg(unix)]
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use pacer_js_json::quoted;
use serde_json::{Map, Value};
use std::{fs, io::Read, path::Path};

/// Deepest node (root 0) a native registry read accepts.
const DEPTH: usize = 128;

/// The regular file at `path`, or `None`. The metadata check keeps FIFOs and other special
/// files from being opened at all; `O_NONBLOCK` also covers a file replaced after that check,
/// and is cleared once `fstat` confirms a regular file.
fn open_regular(path: &Path) -> Option<fs::File> {
    if !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(OFlag::O_NONBLOCK.bits());
    }
    let Ok(file) = options.open(path) else {
        return None;
    };
    match file.metadata() {
        Ok(metadata) if metadata.is_file() => {}
        _ => return None,
    }
    #[cfg(unix)]
    {
        let Ok(flags) = fcntl(&file, FcntlArg::F_GETFL) else {
            return None;
        };
        let flags = OFlag::from_bits_retain(flags).difference(OFlag::O_NONBLOCK);
        if fcntl(&file, FcntlArg::F_SETFL(flags)).is_err() {
            return None;
        }
    }
    Some(file)
}

/// Whether the quoted value nests no deeper than `DEPTH`.
fn within_depth(value: &Value) -> bool {
    let mut stack = vec![(value, 0)];
    while let Some((value, depth)) = stack.pop() {
        if depth > DEPTH {
            return false;
        }
        match value {
            Value::Array(items) => stack.extend(items.iter().map(|item| (item, depth + 1))),
            Value::Object(map) => stack.extend(map.values().map(|item| (item, depth + 1))),
            _ => {}
        }
    }
    true
}

/// `readJson(path)` in the quoted representation; `None` stands for its `null`. Symlinks are
/// followed; directories, special files, unreadable files, unparsable text and registries
/// nested past `DEPTH` all read as `null`. Lone surrogates survive as quoted UTF-16 units.
pub(crate) fn read_json(path: &Path) -> Option<Value> {
    let mut file = open_regular(path)?;
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return None;
    }
    match quoted::parse_file(&bytes) {
        Ok(value) if within_depth(&value) => Some(value),
        _ => None,
    }
}

/// A write would target a directory at either registry path.
pub(crate) fn directory_at(home: &Path) -> bool {
    let state = home.join("state");
    state.join("repos.json").is_dir() || state.join("repo-paths.json").is_dir()
}

/// Integer-index keys, which JavaScript objects enumerate first.
pub(crate) fn index_key(key: &str) -> Option<u32> {
    key.parse::<u32>()
        .ok()
        .filter(|n| *n != u32::MAX && n.to_string() == key)
}

/// `{ ...(value ?? {}) }` in JavaScript own-key order: arrays and strings spread into index
/// keys, other primitives into nothing, and index keys come first in ascending order.
pub(crate) fn spread(value: Option<Value>) -> Map<String, Value> {
    let mut pairs: Vec<(String, Value)> = match value.filter(|value| !quoted::nonfinite(value)) {
        Some(Value::Object(map)) => map.into_iter().collect(),
        Some(Value::Array(items)) => items
            .into_iter()
            .enumerate()
            .map(|(i, item)| (i.to_string(), item))
            .collect(),
        Some(Value::String(text)) => quoted::utf16(&text)
            .into_iter()
            .enumerate()
            .map(|(i, unit)| (i.to_string(), Value::String(quoted::from_units(&[unit]))))
            .collect(),
        _ => Vec::new(),
    };
    pairs.sort_by_key(|(key, _)| index_key(key).map_or((1, 0), |n| (0, n)));
    pairs.into_iter().collect()
}

/// The text of a quoted string; lone surrogates read as the replacement character.
pub(crate) fn text(quoted: &str) -> String {
    String::from_utf16_lossy(&quoted::utf16(quoted))
}

/// The quoted form of Unicode text.
pub(crate) fn quote(text: &str) -> String {
    quoted::from_units(&text.encode_utf16().collect::<Vec<_>>())
}

/// A string that looks like a relative checkout path (Q4), as opposed to an ordinary key.
fn relative(key: &str) -> bool {
    let key = text(key);
    key.contains('/') && !key.starts_with('/')
}

/// A registry entry as `listRepos` and `labelsFor` read it.
pub(crate) struct Entry {
    /// The registry key (quoted) the entry is stored under.
    pub(crate) name: String,
    pub(crate) key: String,
    pub(crate) path: String,
    /// `Number(lastUsed)`, the sort key of `b.lastUsed - a.lastUsed`.
    pub(crate) last_used: f64,
}

impl Entry {
    /// `None` for entries `listRepos` skips: not an object, a `key` or `path` that is not a
    /// string, and relative paths (Q4). A `lastUsed` whose conversion throws reads as NaN.
    fn read(name: &str, value: &Value) -> Option<Self> {
        let field = |name: &str| value.get(name).and_then(Value::as_str);
        let path = field("path").filter(|path| path.starts_with('/'))?;
        let last_used = match value.get("lastUsed") {
            Some(last_used) => quoted::js_number(last_used).unwrap_or(f64::NAN),
            None => f64::NAN,
        };
        Some(Self {
            name: name.to_owned(),
            key: text(field("key")?),
            path: text(path),
            last_used,
        })
    }
}

/// Sorts newest first like `b.lastUsed - a.lastUsed`. A NaN (missing, throwing or
/// non-numeric) key sorts after every finite value; ties keep registry file order.
pub(crate) fn newest_first(entries: &mut [&Entry]) {
    use std::cmp::Ordering;
    entries.sort_by(|a, b| match (a.last_used.is_nan(), b.last_used.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => b
            .last_used
            .partial_cmp(&a.last_used)
            .unwrap_or(Ordering::Equal),
    });
}

/// The spread registry and aliases.
pub(crate) struct Registry {
    pub(crate) reg: Map<String, Value>,
    pub(crate) aliases: Map<String, Value>,
}

impl Registry {
    /// Both spread files; directories, special files and unreadable text read as `{}`.
    pub(crate) fn read(home: &Path) -> Self {
        let state = home.join("state");
        Self {
            reg: spread(read_json(&state.join("repos.json"))),
            aliases: spread(read_json(&state.join("repo-paths.json"))),
        }
    }

    /// The entries `listRepos` can read, in registry order; others are skipped.
    pub(crate) fn entries(&self) -> Vec<Entry> {
        self.reg
            .iter()
            .filter_map(|(name, value)| Entry::read(name, value))
            .collect()
    }

    /// `reg[aliases[root] ?? root]`. A relative path alias (Q4) or a value whose conversion
    /// throws is treated as absent; every other converted key is read as an ordinary own key,
    /// including the names of `Object.prototype` properties.
    fn lookup(&self, root: &str) -> Option<Entry> {
        let name = match self.aliases.get(root) {
            None | Some(Value::Null) => root.to_owned(),
            Some(main) => match quoted::js_string(main) {
                Some(key) if !relative(&key) => key,
                _ => root.to_owned(),
            },
        };
        Entry::read(&name, self.reg.get(&name)?)
    }

    /// `registered`: the entry of the longest registered root or linked-checkout alias that
    /// holds `real`, a canonical path.
    pub(crate) fn registered(&self, real: &str) -> Option<Entry> {
        let mut roots: Vec<&String> = self.reg.keys().chain(self.aliases.keys()).collect();
        roots.sort_by_key(|root| std::cmp::Reverse(quoted::utf16(root).len()));
        let root = roots.into_iter().find(|root| {
            let root = text(root);
            real == root || real.starts_with(&format!("{root}/"))
        })?;
        // `root ? … : undefined`: the empty root matches every path but is falsy.
        if root.is_empty() {
            return None;
        }
        self.lookup(root)
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn regular_files_are_read_with_o_nonblock_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repos.json");
        fs::write(&path, "{}").unwrap();
        let file = open_regular(&path).expect("did not open as a regular file");
        let flags = OFlag::from_bits_retain(fcntl(&file, FcntlArg::F_GETFL).unwrap());
        assert!(!flags.contains(OFlag::O_NONBLOCK));
    }
}
