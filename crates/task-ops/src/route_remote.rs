//! Native `routing.route` residuals: the classifier's local `rules` decision and the
//! pure part of `remoteExclusion` (`src/remote/eligibility.ts:86`).
//!
//! A native door cannot run the HTTP/SSH classifier adapters or probe a host itself, so the
//! effects a route preview needs arrive in the usage-broker parts, the same seam the
//! account and provider rows use. The decisions those effects feed — which kind a goal
//! names, whether a paused/unreachable host excludes its runner — are made here.
use pacer_foundation::Ctx;
use pacer_lifecycle::resolve_runner;
use serde_json::{Value, json};

/// `TASK_KINDS` minus `feature`, which the rules classifier adds by keyword.
const KEYWORD_KINDS: &[(&str, &[&str])] = &[
    ("tests", &["test", "tests", "testing"]),
    ("docs", &["doc", "docs", "documentation"]),
    ("rename", &["rename", "renaming"]),
    ("migration", &["migrate", "migration", "migrating"]),
    ("debug", &["debug", "debugging", "bug", "bugs", "fix"]),
    ("refactor", &["refactor", "refactoring"]),
    (
        "performance",
        &["performance", "optimize", "optimization", "optimizing"],
    ),
    ("boilerplate", &["boilerplate", "scaffold", "scaffolding"]),
    ("research", &["research", "investigate", "investigation"]),
];
const FEATURE_WORDS: &[&str] = &["add", "implement", "build", "create", "support"];

/// ASCII-only word boundary: `src` yields a match only for whole words, case-insensitively.
fn contains_word(text: &str, word: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let needle = word.as_bytes();
    if needle.is_empty() || needle.len() > bytes.len() {
        return false;
    }
    let word_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    (0..=bytes.len() - needle.len()).any(|start| {
        bytes[start..start + needle.len()] == *needle
            && (start == 0 || !word_byte(bytes[start - 1]))
            && (start + needle.len() == bytes.len() || !word_byte(bytes[start + needle.len()]))
    })
}

/// `rulesClassifier.ask`'s `task_kind` branch (`plugins/pacer-classify/rules.ts:47-58`).
/// `None` is the classifier's `default` answer, which `routing.ts:33` ignores.
pub fn rules_kind(goal: &str, planner_kind: Option<&str>) -> Option<&'static str> {
    const KINDS: &[&str] = &[
        "boilerplate",
        "tests",
        "docs",
        "rename",
        "migration",
        "feature",
        "debug",
        "refactor",
        "performance",
        "unfamiliar-code",
        "research",
    ];
    if let Some(kind) = planner_kind
        && let Some(known) = KINDS.iter().copied().find(|known| *known == kind)
    {
        return Some(known);
    }
    let matches: Vec<&str> = KEYWORD_KINDS
        .iter()
        .filter(|(_, words)| words.iter().any(|word| contains_word(goal, word)))
        .map(|(kind, _)| *kind)
        .collect();
    match matches.as_slice() {
        [only] => Some(only),
        [] if FEATURE_WORDS.iter().any(|word| contains_word(goal, word)) => Some("feature"),
        _ => None,
    }
}

/// The SHA-256 target key `readHostReachability`/`fresh` compare (`eligibility.ts:19`).
fn target_key(alias: &str, ssh: &str) -> String {
    use sha2::{Digest, Sha256};
    let input = json!([alias, ssh]).to_string();
    Sha256::digest(input.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A fresh cached reading, as `fresh` (`eligibility.ts:20`) decides it. A probe is an effect
/// the native door cannot perform here (S2), so an absent or stale reading is unreachable.
fn cached_reachable(ctx: &Ctx, strategy: &Value, alias: &str) -> bool {
    let Some(ssh) = strategy["hosts"][alias]["ssh"].as_str() else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(ctx.pacer_home.join("cache/hosts.json")) else {
        return false;
    };
    let Ok(cache) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    let reading = &cache[alias];
    let Some(at) = reading["at"].as_f64() else {
        return false;
    };
    reading["target"].as_str() == Some(target_key(alias, ssh).as_str())
        && ctx.now >= at
        && ctx.now - at < 60.0
        && reading["reachable"].as_bool() == Some(true)
}

/// `remoteExclusion` for a route preview: no task facts, only connectivity. Paused hosts and
/// plugin availability are decided before the reachability reading, as in TypeScript.
pub fn remote_exclusion(
    ctx: &Ctx,
    strategy: &Value,
    runner_id: &str,
    parts: &Value,
) -> Option<String> {
    // A bridge carrying already-decided exclusions is authoritative: a runner missing
    // from the map is reachable, as the TS mock's `excluded[runnerId] ?? null` is.
    if let Some(excluded) = parts["excluded"].as_object() {
        return excluded
            .get(runner_id)
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned);
    }
    let alias = resolve_runner(strategy, runner_id)?.get("host")?.as_str()?;
    if strategy["hosts"][alias]["paused"].as_bool() == Some(true) {
        return Some(format!("{alias} paused"));
    }
    if let Some(reason) = parts["pluginAvailability"]
        .as_str()
        .filter(|reason| !reason.is_empty())
    {
        return Some(reason.to_owned());
    }
    let up = parts["reachability"][alias]
        .as_bool()
        .unwrap_or_else(|| cached_reachable(ctx, strategy, alias));
    if up {
        None
    } else {
        Some(format!("host {alias} unreachable"))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn rules_kind_matches_the_plugin_keywords() {
        assert_eq!(rules_kind("write tests", None), Some("tests"));
        assert_eq!(rules_kind("update the documentation", None), Some("docs"));
        assert_eq!(rules_kind("rename the helper", None), Some("rename"));
        assert_eq!(rules_kind("add a feature", None), Some("feature"));
        assert_eq!(rules_kind("tests and docs", None), None); // default kind
        assert_eq!(rules_kind("unclear", None), None);
        assert_eq!(rules_kind("write tests", Some("docs")), Some("docs"));
        assert_eq!(rules_kind("write tests", Some("nope")), Some("tests"));
    }

    #[test]
    fn a_paused_host_is_excluded_before_reachability() {
        let ctx = Ctx::with(
            "/home".into(),
            "/home/.pacer".into(),
            Default::default(),
            1_700_000_000.0,
        );
        let strategy = json!({
            "hosts": {"box": {"ssh": "box", "paused": true}},
            "runners": {"codex@box": {"host": "box"}},
        });
        assert_eq!(
            remote_exclusion(&ctx, &strategy, "codex@box", &json!({})),
            Some("box paused".into())
        );
        let strategy = json!({
            "hosts": {"box": {"ssh": "box"}},
            "runners": {"codex@box": {"host": "box"}},
        });
        assert_eq!(
            remote_exclusion(
                &ctx,
                &strategy,
                "codex@box",
                &json!({"reachability": {"box": false}})
            ),
            Some("host box unreachable".into())
        );
        assert_eq!(
            remote_exclusion(
                &ctx,
                &strategy,
                "codex@box",
                &json!({"reachability": {"box": true}})
            ),
            None
        );
        assert_eq!(
            remote_exclusion(
                &ctx,
                &strategy,
                "codex@box",
                &json!({"pluginAvailability": "SSH remote caller plugin pacer-remote-caller is unavailable", "reachability": {"box": true}})
            ),
            Some("SSH remote caller plugin pacer-remote-caller is unavailable".into())
        );
        assert_eq!(remote_exclusion(&ctx, &strategy, "codex", &json!({})), None);
    }
}
