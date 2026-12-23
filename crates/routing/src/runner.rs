//! Runner id resolution (`src/config/runner-id.ts`) over a validated strategy.
//!
//! `pacer-lifecycle` carries the same function until S1.9a deletes it; this crate sits in the
//! same layer and may not depend on it.
use serde_json::Value;

const AGENTS: [&str; 6] = ["claude-code", "codex", "cursor", "grok", "agy", "opencode"];

fn segment(s: &str) -> bool {
    s.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn host_segment(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// JavaScript truthiness of a JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Bool(true) | Value::Array(_) | Value::Object(_) => true,
    }
}

/// Why `id` cannot take a plain task pinned to `model`: it declares its models, without that one
/// (the slots filter of `src/tasks/runner.ts`). A runner that declares none takes any model.
pub fn undeclared_model(strategy: &Value, id: &str, model: &Value) -> Option<String> {
    let model = model.as_str()?;
    let declared = resolve_runner(strategy, id)?["models"].as_array()?;
    (!declared.is_empty() && !declared.iter().any(|m| m["id"] == model))
        .then(|| format!("pinned model {model} is not declared by {id}"))
}

/// The configured runner an id, alias, endpoint shorthand or default-account spelling names.
pub fn resolve_runner<'a>(s: &'a Value, id: &str) -> Option<&'a Value> {
    let runners = s["runners"].as_object()?;
    if let Some(runner) = runners.get(id) {
        return Some(runner);
    }
    if let Some(alias) = s["runnerAliases"][id].as_str().filter(|s| !s.is_empty())
        && let Some(runner) = runners.get(alias)
    {
        return Some(runner);
    }
    let (agent, account, host) = if s["accounts"][id]["kind"] == "endpoint" && !AGENTS.contains(&id)
    {
        ("opencode", Some(id), None)
    } else {
        let mut hosted = id.split('@');
        let left = hosted.next()?;
        let host = hosted.next();
        if hosted.next().is_some() {
            return None;
        }
        let mut accounts = left.split('#');
        let agent = accounts.next()?;
        let account = accounts.next();
        if accounts.next().is_some() {
            return None;
        }
        if !AGENTS.contains(&agent)
            || !segment(agent)
            || account.is_some_and(|a| !segment(a))
            || host.is_some_and(|h| !segment(h))
        {
            return None;
        }
        (agent, account, host.filter(|h| *h != "local"))
    };
    let kind = match agent {
        "claude-code" => "claude",
        "codex" => "codex",
        "cursor" => "cursor",
        "grok" => "grok",
        "agy" => "agy",
        _ => "endpoint",
    };
    let default = if agent != "opencode" {
        let defaults: Vec<_> = s["accounts"]
            .as_object()
            .into_iter()
            .flat_map(|a| a.values())
            .filter(|a| a["kind"] == kind && !truthy(&a["home"]) && !truthy(&a["orcaAccount"]))
            .collect();
        (defaults.len() == 1)
            .then(|| defaults[0]["name"].as_str())
            .flatten()
    } else {
        None
    };
    let mut canonical = agent.to_owned();
    if let Some(account) = account.filter(|a| Some(*a) != default) {
        canonical.push('#');
        canonical.push_str(account);
    }
    if let Some(host) = host {
        canonical.push('@');
        canonical.push_str(host);
    }
    runners.get(&canonical)
}

/// The host a runner id names (`agent[#account]@host`), `None` for a local runner.
pub fn runner_host(id: &str) -> Option<&str> {
    let (runner, host) = id.rsplit_once('@')?;
    if host == "local" || !host_segment(host) {
        return None;
    }
    let mut parts = runner.split('#');
    let agent = parts.next()?;
    if !AGENTS.contains(&agent) {
        return None;
    }
    if let Some(account) = parts.next()
        && !host_segment(account)
    {
        return None;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_aliases_defaults_and_hosts() {
        let s = json!({
            "runners": {"codex": {"id": "codex"}, "codex#work": {"id": "codex#work"},
                "codex@box": {"id": "codex@box"}},
            "runnerAliases": {"fast": "codex#work"},
            "accounts": {"main": {"name": "main", "kind": "codex"}},
        });
        assert_eq!(
            resolve_runner(&s, "fast"),
            Some(&json!({"id": "codex#work"}))
        );
        assert_eq!(
            resolve_runner(&s, "codex#main"),
            Some(&json!({"id": "codex"}))
        );
        assert_eq!(
            resolve_runner(&s, "codex@local"),
            Some(&json!({"id": "codex"}))
        );
        assert_eq!(
            resolve_runner(&s, "codex@box"),
            Some(&json!({"id": "codex@box"}))
        );
        assert!(resolve_runner(&s, "nope").is_none());
        assert!(resolve_runner(&s, "codex@a@b").is_none());
        assert_eq!(runner_host("codex@box"), Some("box"));
        assert_eq!(runner_host("codex#a@box"), Some("box"));
        assert_eq!(runner_host("codex@local"), None);
        assert_eq!(runner_host("codex"), None);
    }
}
