#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use std::collections::HashMap as Map;

fn rules(state: Value, decision: Decision) -> Answer {
    Rules
        .ask(&state, decision, Duration::from_secs(3))
        .expect("rules answer")
}

#[test]
fn a_planner_tag_gives_confidence_one() {
    let a = rules(
        json!({"goal": "fix tests", "planner_kind": "docs"}),
        Decision::TaskKind,
    );
    assert_eq!((a.value, a.confidence), (json!("docs"), 1.0));
    let a = rules(
        json!({"goal": "fix it", "planner_kind": "nonsense"}),
        Decision::TaskKind,
    );
    assert_eq!(a.value, json!("debug"));
}

#[test]
fn exactly_one_keyword_group_gives_point_seven() {
    for (goal, kind) in [
        ("write tests for the parser", "tests"),
        ("update the Documentation", "docs"),
        ("rename the module", "rename"),
        ("migrate to v2", "migration"),
        ("fix the flaky thing", "debug"),
        ("refactor the loop", "refactor"),
        ("optimize startup", "performance"),
        ("scaffold a service", "boilerplate"),
        ("investigate the leak", "research"),
    ] {
        let a = rules(json!({"goal": goal}), Decision::TaskKind);
        assert_eq!((a.value, a.confidence), (json!(kind), 0.7), "{goal}");
    }
}

#[test]
fn several_groups_or_none_fall_to_default_and_a_verb_gives_feature() {
    let both = rules(json!({"goal": "fix the tests"}), Decision::TaskKind);
    assert_eq!((both.value, both.confidence), (json!("default"), 0.5));
    let feature = rules(json!({"goal": "add a settings page"}), Decision::TaskKind);
    assert_eq!((feature.value, feature.confidence), (json!("feature"), 0.6));
    let none = rules(json!({"goal": "ponder"}), Decision::TaskKind);
    assert_eq!(none.value, json!("default"));
    // JavaScript word boundaries are ASCII: an accented neighbour still bounds the word.
    let accent = rules(json!({"goal": "testé"}), Decision::TaskKind);
    assert_eq!(accent.value, json!("tests"));
    let word = rules(json!({"goal": "contests"}), Decision::TaskKind);
    assert_eq!(word.value, json!("default"));
}

#[test]
fn scope_context_and_constraints_count_as_the_brief() {
    let a = rules(
        json!({"goal": "do it", "scope": "docs"}),
        Decision::TaskKind,
    );
    assert_eq!(a.value, json!("docs"));
    let a = rules(
        json!({"goal": "do it", "context": "bug"}),
        Decision::TaskKind,
    );
    assert_eq!(a.value, json!("debug"));
}

#[test]
fn difficulty_starts_at_the_kind_and_loses_a_tenth_per_penalty() {
    let base = rules(json!({"goal": "g", "kind": "docs"}), Decision::Difficulty);
    assert_eq!((base.value, base.confidence), (json!(0.9), 0.6));
    let long = "x".repeat(2001);
    let a = rules(json!({"goal": long, "kind": "docs"}), Decision::Difficulty);
    assert_eq!(a.value, json!(0.8));
    let scope = "a,b,c,d,e,f";
    let a = rules(
        json!({"goal": "g", "scope": scope, "repo_files": 6000, "kind": "debug"}),
        Decision::Difficulty,
    );
    assert_eq!(a.value, json!(0.3));
    let a = rules(json!({"goal": "g"}), Decision::Difficulty);
    assert_eq!(a.value, json!(0.7));
}

#[test]
fn guard_and_result_check_follow_the_plugin() {
    let g = |t: &str| rules(json!({"subagent_type": t}), Decision::Guard).value;
    assert_eq!(g("Explore"), json!(false));
    assert_eq!(g("code-reviewer"), json!(false));
    assert_eq!(g("pacer-helper"), json!(false));
    assert_eq!(g("foo-executor"), json!(false));
    assert_eq!(g("general-purpose"), json!(true));
    let r = rules(
        json!({"acceptance": {"passed": true, "tail": "ok"}}),
        Decision::ResultCheck,
    );
    assert_eq!((r.value, r.confidence), (json!(true), 0.95));
    let r = rules(
        json!({"acceptance": {"passed": false, "tail": " "}}),
        Decision::ResultCheck,
    );
    assert_eq!(r.confidence, 0.6);
    let r = rules(json!({"status": "done"}), Decision::ResultCheck);
    assert_eq!((r.value, r.confidence), (json!(true), 0.5));
}

struct Fixed(&'static str, Result<f64, &'static str>);
impl Classifier for Fixed {
    fn id(&self) -> &str {
        self.0
    }
    fn external(&self) -> bool {
        true
    }
    fn ask(&self, _: &Value, _: Decision, _: Duration) -> Result<Answer, String> {
        self.1
            .map(|confidence| Answer {
                value: json!("tests"),
                confidence,
                probabilities: None,
                latency_ms: 4.0,
                cost_usd: 0.0,
            })
            .map_err(str::to_owned)
    }
}

fn ctx(dir: &std::path::Path) -> Ctx {
    Ctx::with(dir.into(), dir.join(".pacer"), Map::new(), 10.0)
}

fn configured(extra: Value) -> Config {
    let mut section = json!({"default": "ollama"});
    for (k, v) in extra.as_object().into_iter().flatten() {
        section[k] = v.clone();
    }
    Config::from_strategy(&json!({"classifier": section}))
}

#[test]
fn a_low_confidence_or_failing_adapter_falls_back_to_the_rules_and_is_logged() {
    let dir = tempfile::tempdir().expect("dir");
    let ctx = ctx(dir.path());
    let state = json!({"goal": "write tests", "planner_kind": null});
    let ask = |use_adapter| Ask {
        decision: Decision::TaskKind,
        state: &state,
        acted_on: false,
        task_id: None,
        use_adapter,
    };
    let mut adapters = Adapters::new();
    adapters.register(Box::new(Fixed("ollama", Ok(0.3))));
    let done = decide(&ctx, &configured(json!({})), &adapters, &ask(None)).expect("decided");
    assert!(done.fallback);
    assert_eq!(done.adapter, "rules");
    let mut adapters = Adapters::new();
    adapters.register(Box::new(Fixed("ollama", Err("boom Bearer abc123"))));
    let done = decide(&ctx, &configured(json!({})), &adapters, &ask(None)).expect("decided");
    assert!(done.fallback);
    let missing =
        decide(&ctx, &configured(json!({})), &Adapters::new(), &ask(None)).expect("decided");
    assert_eq!(missing.adapter, "rules");
    let confident = decide(
        &ctx,
        &configured(json!({})),
        &{
            let mut a = Adapters::new();
            a.register(Box::new(Fixed("ollama", Ok(0.9))));
            a
        },
        &ask(None),
    )
    .expect("decided");
    assert_eq!(
        (confident.adapter.as_str(), confident.fallback),
        ("ollama", false)
    );
    let log = std::fs::read_to_string(ctx.pacer_home.join("decisions.jsonl")).expect("log");
    let lines: Vec<Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0]["fallback_reason"], "confidence 0.3 below 0.6");
    assert_eq!(lines[0]["attempted"]["confidence"], 0.3);
    assert_eq!(lines[1]["fallback_reason"], "boom Bearer [redacted]");
    assert_eq!(lines[0]["state_hash"].as_str().map(str::len), Some(16));
    assert_eq!(lines[3]["adapter"], "ollama");
}

#[test]
fn a_tagged_kind_is_answered_by_the_rules_and_a_default_is_no_kind() {
    let dir = tempfile::tempdir().expect("dir");
    let ctx = ctx(dir.path());
    let cfg = Config::from_strategy(&json!({}));
    let none = Adapters::new();
    let tagged = task_kind_state("whatever", None, None, None, Some("refactor"));
    assert_eq!(
        classify_task_kind(&ctx, &cfg, &none, &tagged, None, true),
        Some(("refactor".into(), KindSource::Planner))
    );
    let goal = task_kind_state("fix the flaky parser", None, None, None, None);
    assert_eq!(
        classify_task_kind(&ctx, &cfg, &none, &goal, None, false),
        Some(("debug".into(), KindSource::Classifier))
    );
    let vague = task_kind_state("ponder", None, None, None, None);
    assert_eq!(
        classify_task_kind(&ctx, &cfg, &none, &vague, None, false),
        None
    );
}

#[test]
fn logged_state_is_trimmed_by_default_and_full_when_configured() {
    let long = "y".repeat(300);
    let state = json!({"goal": format!("see /home/me/x {long}")});
    let trimmed = redact_state(&state, "/home/me");
    let text = trimmed["goal"].as_str().expect("text");
    assert!(text.starts_with("see ~/x "));
    assert!(text.ends_with("..."));
    assert_eq!(
        redact_state(&json!("/home/meat"), "/home/me"),
        json!("/home/meat")
    );
    assert_eq!(Config::from_strategy(&json!({})).log_state, "trimmed");
    assert_eq!(configured(json!({})).log_state, "full");
    assert_eq!(state_hash(&json!({"a": 1})).len(), 16);
}
