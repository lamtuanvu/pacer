//! `validateClassifier` (`src/config/classifier.ts`): whether a strategy's `classifier` section
//! is acceptable. Only validity matters to the callers (`dispatch.explain` reports
//! `classifier_unavailable` with `invalid_config` when it is not), so this returns the problem
//! paths in TypeScript's order rather than the configuration it would build.
use pacer_foundation::js_semantics::JsTrim;
use serde_json::{Map, Value};

const ADAPTER_IDS: [&str; 3] = ["rules", "ollama", "jev"];
const DECISIONS: [&str; 4] = ["task_kind", "difficulty", "guard", "result_check"];

struct Check {
    problems: Vec<String>,
}

impl Check {
    fn problem(&mut self, text: String) {
        self.problems.push(text);
    }

    /// `object(value, path)`: absent reads as `{}`, a non-mapping is a problem.
    fn object<'a>(
        &mut self,
        value: Option<&'a Value>,
        path: &str,
        empty: &'a Map<String, Value>,
    ) -> &'a Map<String, Value> {
        match value {
            None => empty,
            Some(Value::Object(map)) => map,
            Some(_) => {
                self.problem(format!("{path} must be a mapping"));
                empty
            }
        }
    }

    fn keys(&mut self, map: &Map<String, Value>, allowed: &[&str], path: &str) {
        for key in map.keys() {
            if !allowed.contains(&key.as_str()) {
                self.problem(format!("{path}.{key}: unknown key"));
            }
        }
    }

    fn adapter(
        &mut self,
        value: Option<&Value>,
        fallback: &'static str,
        path: &str,
    ) -> &'static str {
        match value {
            None => fallback,
            Some(Value::String(id)) => match ADAPTER_IDS.iter().find(|a| **a == id) {
                Some(found) => found,
                None => {
                    self.problem(format!("{path} must be one of rules, ollama, jev"));
                    fallback
                }
            },
            Some(_) => {
                self.problem(format!("{path} must be one of rules, ollama, jev"));
                fallback
            }
        }
    }

    fn number(
        &mut self,
        value: Option<&Value>,
        path: &str,
        valid: impl Fn(f64) -> bool,
        requirement: &str,
    ) {
        match value {
            None => {}
            Some(Value::Number(n)) if n.as_f64().is_some_and(&valid) => {}
            Some(_) => self.problem(format!("{path} must be {requirement}")),
        }
    }

    fn unit(&mut self, value: Option<&Value>, path: &str) {
        self.number(
            value,
            path,
            |n| (0.0..=1.0).contains(&n),
            "a number in [0,1]",
        );
    }

    fn positive(&mut self, value: Option<&Value>, path: &str) {
        self.number(value, path, |n| n > 0.0, "a positive number");
    }

    fn boolean(&mut self, value: Option<&Value>, path: &str) {
        if value.is_some_and(|v| !v.is_boolean()) {
            self.problem(format!("{path} must be a boolean"));
        }
    }

    fn string(&mut self, value: Option<&Value>, path: &str) {
        match value {
            None => {}
            Some(Value::String(text)) if !text.js_trim().is_empty() => {}
            Some(_) => self.problem(format!("{path} must be a non-empty string")),
        }
    }

    fn url(&mut self, value: Option<&Value>, path: &str) {
        match value {
            None => {}
            Some(Value::String(text))
                if url::Url::parse(text).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) => {}
            Some(_) => self.problem(format!("{path} must be an http(s) URL")),
        }
    }

    fn price(&mut self, value: Option<&Value>, path: &str) {
        if !matches!(value, None | Some(Value::Null)) {
            self.number(value, path, |n| n >= 0.0, "a non-negative number");
        }
    }
}

/// The problems of `raw` (the strategy's `classifier` mapping, tiers already keyed by provider
/// id) against the strategy's `providers` mapping. Empty means valid.
pub fn classifier_problems(raw: Option<&Value>, providers: &Map<String, Value>) -> Vec<String> {
    let empty = Map::new();
    let mut c = Check {
        problems: Vec::new(),
    };
    let input = c.object(raw, "classifier", &empty);
    c.keys(
        input,
        &[
            "default",
            "decisions",
            "shadow",
            "shadow_external",
            "timeout_ms",
            "log_state",
            "tiers",
            "adapters",
            "bench",
        ],
        "classifier",
    );
    let default = c.adapter(input.get("default"), "rules", "classifier.default");
    let decision_input = c.object(input.get("decisions"), "classifier.decisions", &empty);
    c.keys(decision_input, &DECISIONS, "classifier.decisions");
    for name in DECISIONS {
        let path = format!("classifier.decisions.{name}");
        let d = c.object(decision_input.get(name), &path, &empty);
        c.keys(
            d,
            &["use", "min_confidence", "verify_kind", "max_for_cheap"],
            &path,
        );
        c.adapter(d.get("use"), default, &format!("{path}.use"));
        c.unit(d.get("min_confidence"), &format!("{path}.min_confidence"));
        c.boolean(d.get("verify_kind"), &format!("{path}.verify_kind"));
        c.unit(d.get("max_for_cheap"), &format!("{path}.max_for_cheap"));
    }
    match input.get("shadow") {
        None => {}
        Some(Value::Array(list)) => {
            for (i, value) in list.iter().enumerate() {
                c.adapter(Some(value), "rules", &format!("classifier.shadow[{i}]"));
            }
        }
        Some(_) => c.problem("classifier.shadow must be a list".to_owned()),
    }
    if let Some(state) = input.get("log_state")
        && !matches!(state.as_str(), Some("full" | "trimmed" | "none"))
    {
        c.problem("classifier.log_state must be one of full, trimmed, none".to_owned());
    }
    for (id, tier) in c.object(input.get("tiers"), "classifier.tiers", &empty) {
        if !providers.contains_key(id) {
            c.problem(format!("classifier.tiers.{id}: unknown provider"));
        }
        if !matches!(tier.as_str(), Some("cheap" | "capable")) {
            c.problem(format!("classifier.tiers.{id} must be cheap or capable"));
        }
    }
    let adapters = c.object(input.get("adapters"), "classifier.adapters", &empty);
    c.keys(adapters, &["ollama", "jev"], "classifier.adapters");
    let local = c.object(adapters.get("ollama"), "classifier.adapters.ollama", &empty);
    let jev = c.object(adapters.get("jev"), "classifier.adapters.jev", &empty);
    c.keys(
        local,
        &["base_url", "model", "max_tokens", "key_env"],
        "classifier.adapters.ollama",
    );
    c.keys(
        jev,
        &[
            "base_url",
            "model",
            "key_env",
            "usd_per_mtok_in",
            "usd_per_mtok_out",
        ],
        "classifier.adapters.jev",
    );
    let bench = c.object(input.get("bench"), "classifier.bench", &empty);
    c.keys(bench, &["redact", "timeout_ms"], "classifier.bench");
    c.boolean(input.get("shadow_external"), "classifier.shadow_external");
    c.positive(input.get("timeout_ms"), "classifier.timeout_ms");
    c.url(local.get("base_url"), "classifier.adapters.ollama.base_url");
    c.string(local.get("model"), "classifier.adapters.ollama.model");
    c.number(
        local.get("max_tokens"),
        "classifier.adapters.ollama.max_tokens",
        |n| n > 0.0 && n.fract() == 0.0,
        "a positive integer",
    );
    if !matches!(local.get("key_env"), None | Some(Value::Null)) {
        c.string(local.get("key_env"), "classifier.adapters.ollama.key_env");
    }
    c.url(jev.get("base_url"), "classifier.adapters.jev.base_url");
    c.string(jev.get("model"), "classifier.adapters.jev.model");
    c.string(jev.get("key_env"), "classifier.adapters.jev.key_env");
    c.price(
        jev.get("usd_per_mtok_in"),
        "classifier.adapters.jev.usd_per_mtok_in",
    );
    c.price(
        jev.get("usd_per_mtok_out"),
        "classifier.adapters.jev.usd_per_mtok_out",
    );
    c.boolean(bench.get("redact"), "classifier.bench.redact");
    c.positive(bench.get("timeout_ms"), "classifier.bench.timeout_ms");
    c.problems
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn problems(raw: Value) -> Vec<String> {
        let providers = json!({"p": {}});
        classifier_problems(Some(&raw), providers.as_object().unwrap())
    }

    #[test]
    fn the_empty_and_the_documented_sections_are_valid() {
        assert!(problems(json!({})).is_empty());
        assert!(classifier_problems(None, &Map::new()).is_empty());
        assert!(
            problems(json!({
                "default": "ollama", "shadow": ["jev"], "shadow_external": true, "timeout_ms": 500,
                "log_state": "none", "tiers": {"p": "cheap"},
                "decisions": {"difficulty": {"use": "rules", "min_confidence": 0.5, "verify_kind": true}},
                "adapters": {"ollama": {"base_url": "http://127.0.0.1:1/v1", "max_tokens": 64, "key_env": null},
                             "jev": {"usd_per_mtok_in": 1, "usd_per_mtok_out": null}},
                "bench": {"redact": false, "timeout_ms": 10},
            }))
            .is_empty()
        );
    }

    #[test]
    fn each_kind_of_mistake_is_a_problem() {
        for raw in [
            json!({"default": "bogus"}),
            json!({"unknown": 1}),
            json!({"decisions": {"nope": {}}}),
            json!({"decisions": {"guard": {"min_confidence": 2}}}),
            json!({"decisions": {"guard": "x"}}),
            json!({"shadow": "rules"}),
            json!({"shadow": ["x"]}),
            json!({"log_state": "loud"}),
            json!({"tiers": {"missing": "cheap"}}),
            json!({"tiers": {"p": "fast"}}),
            json!({"adapters": {"ollama": {"base_url": "ftp://h"}}}),
            json!({"adapters": {"ollama": {"max_tokens": 1.5}}}),
            json!({"adapters": {"jev": {"key_env": "  "}}}),
            json!({"adapters": {"jev": {"usd_per_mtok_in": -1}}}),
            json!({"timeout_ms": 0}),
            json!({"bench": {"redact": "yes"}}),
        ] {
            assert!(!problems(raw.clone()).is_empty(), "{raw}");
        }
    }
}
