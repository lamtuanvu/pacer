#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::json;
fn graph() -> WorkflowDef {
    serde_json::from_value(json!({"id":"g","version":1,"entry":"a","steps":{
        "a":{"type":"agent","kind":"feature","prompt":"a"},
        "r":{"type":"agent","role":"reviewer","prompt":"r","result":{"required":["verdict"]}},
        "t":{"type":"agent","kind":"tests","prompt":"t"},"done":{"type":"end"}},
        "edges":[{"from":"a","to":"r"},{"from":"r","to":"t"},{"from":"t","to":"done"}]}))
    .unwrap()
}
fn limits() -> GenerateLimits {
    serde_json::from_value(json!({"step_types":["agent","human","fanout"],"max_steps":5,"require_after":{"kind in [feature, debug]":"reviewer"},"require_last":{"kind":"tests"}})).unwrap()
}
#[test]
fn limits_report_together_and_conditional_bypasses_fail() {
    let mut g = graph();
    let mut l = limits();
    assert!(validate_generated(&g, &l, 1).is_empty());
    l.max_steps = 1;
    l.kinds = Some(vec!["docs".into()]);
    l.step_types = vec!["human".into()];
    g.edges.push(EdgeDef {
        from: "a".into(),
        to: "done".into(),
        when: Some("result.skip == true".into()),
        max_loops: None,
    });
    let errors = validate_generated(&g, &l, 3);
    for needle in [
        "max_steps",
        "max_depth",
        "step_types",
        "limits.kinds",
        "require_after",
        "require_last",
    ] {
        assert!(
            errors.iter().any(|e| e.message.contains(needle)),
            "{needle}: {errors:?}"
        );
    }
}
#[test]
fn loops_and_fanout_count_work_and_human_publish_is_refused() {
    let mut g = graph();
    g.edges.push(EdgeDef {
        from: "t".into(),
        to: "a".into(),
        when: None,
        max_loops: Some(2),
    });
    assert!(
        validate_generated(&g, &limits(), 1)
            .iter()
            .any(|e| e.message.contains("budget 9"))
    );
    g.steps.insert("h".into(), serde_json::from_value(json!({"type":"human","decision":"auto","approves":"publish","question":{"text":"yes?","kind":"yes_no"}})).unwrap());
    force_human_must(&mut g);
    assert!(matches!(&g.steps["h"], StepDef::Human(h) if h.decision == Decision::Must));
    assert!(
        validate_generated(&g, &limits(), 1)
            .iter()
            .any(|e| e.path == "steps.h.approves")
    );
}
