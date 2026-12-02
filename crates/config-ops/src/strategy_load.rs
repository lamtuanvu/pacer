//! `loadStrategy` (`src/config/strategy.ts`) with Node's `path.join` path building.
//! Runtime-only error text and Bun's YAML readings are answered natively (S0/Q1): Rust's
//! message, code and hint are the parity contract.
use pacer_config::strategy::{StrategyError, parse_strategy, strategy_path};
use serde_json::Value;
use std::{fs, io, path::{Path, PathBuf}};

/// Node's `path.join(home, name)`: join with `/`, then normalise `.`/`..` lexically while
/// keeping a trailing separator. Unlike `Path::join`, an absolute `name` is appended to
/// `home` rather than replacing it.
pub(crate) fn node_path_join(home: &Path, name: &str) -> PathBuf {
    let home = home.to_string_lossy();
    let joined = match (home.is_empty(), name.is_empty()) {
        (true, _) => name.to_owned(),
        (_, true) => home.into_owned(),
        _ => format!("{home}/{name}"),
    };
    PathBuf::from(node_normalize(&joined))
}

/// `path.posix.normalize` over a joined path: collapse separators, resolve `..` against
/// the segments seen so far, and remember whether the input ended in a separator.
fn node_normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let absolute = path.starts_with('/');
    let trailing = path.ends_with('/');
    let mut out: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => match out.last() {
                Some(last) if *last != ".." => {
                    out.pop();
                }
                Some(_) if !absolute => out.push(".."),
                None if !absolute => out.push(".."),
                _ => {}
            },
            other => out.push(other),
        }
    }
    let body = out.join("/");
    match (absolute, body.is_empty(), trailing) {
        (true, true, _) => "/".into(),
        (true, false, true) => format!("/{body}/"),
        (true, false, false) => format!("/{body}"),
        (false, true, true) => "./".into(),
        (false, true, false) => ".".into(),
        (false, false, true) => format!("{body}/"),
        (false, false, false) => body,
    }
}

/// `loadStrategy` for the active strategy, answered by Rust (S0/Q1). The path is the one
/// Node's `path.join` builds, so `active` names with `..`, repeated separators or a leading
/// slash read the same file TypeScript would.
pub fn native_load(home: &Path) -> Option<Result<Value, StrategyError>> {
    let (_, name) = match strategy_path(home) {
        Ok(found) => found,
        Err(error) => return Some(Err(error)),
    };
    let relative = if name == "default" {
        "strategy.yaml".to_owned()
    } else {
        format!("strategies/{name}.yaml")
    };
    let path = node_path_join(home, &relative);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Some(Err(StrategyError::Missing(path)));
        }
        Err(error) => return Some(Err(error.into())),
    };
    Some(parse_strategy(&text, &path, &name))
}

/// The forward class the pre-B8-5 loader handed to TypeScript: runtime-only error text,
/// YAML shapes Bun may read differently, and `active` names `path.join` resolves elsewhere.
/// Kept for `project.strategy.*`, whose port belongs to another slice.
pub fn strategy_forward_class(home: &Path) -> bool {
    let (rust_path, name) = match strategy_path(home) {
        Ok(found) => found,
        Err(_) => return true,
    };
    let relative = if name == "default" {
        "strategy.yaml".to_owned()
    } else {
        format!("strategies/{name}.yaml")
    };
    if node_path_join(home, &relative) != rust_path {
        return true;
    }
    let text = match fs::read_to_string(&rust_path) {
        Ok(text) => text,
        Err(error) => return error.kind() != io::ErrorKind::NotFound,
    };
    matches!(
        parse_strategy(&text, &rust_path, &name),
        Err(StrategyError::Invalid { problems, .. })
            if problems.iter().any(|problem| problem.starts_with("YAML syntax error: "))
    ) || yaml_may_differ(&text)
}

/// Shapes Bun's YAML reader and the Rust reader read differently, or may.
fn yaml_may_differ(text: &str) -> bool {
    let markers = text
        .split(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}'])
        .enumerate()
        .any(|(i, line)| {
            ["---", "..."].iter().any(|marker| {
                line.strip_prefix(marker)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
                    && (i > 0 || *marker == "...")
            })
        });
    markers
        || text.contains(['\t', '&'])
        || text.contains("<<")
        || text.contains("__proto__")
        || (text.contains(['[', '{']) && text.contains(['|', '>', '!']))
}

/// Whether an operation that needs the active strategy loaded still defers to TypeScript:
/// only when Rust cannot load it at all. Readable strategies are always native now.
pub fn active_strategy_needs_core(home: &Path) -> bool {
    !matches!(native_load(home), Some(Ok(_)))
}

#[cfg(test)]
mod tests;
