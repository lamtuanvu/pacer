#![allow(clippy::unwrap_used)]
use pacer_cli::{
    args::{Parse, parse},
    router::find,
    table::{Stage, VERBS},
};
fn parsed(words: &[&str]) -> pacer_cli::args::Parsed {
    let words: Vec<_> = words.iter().map(|v| v.to_string()).collect();
    let (row, rest) = find(VERBS, &words).unwrap();
    assert_eq!(row.stage, Stage::Native);
    match parse(row, &rest) {
        Parse::Ok(p) => p,
        other => panic!("{other:?}"),
    }
}
#[test]
fn summary_and_step_decision_json_forms_are_distinct() {
    let p = parsed(&[
        "run",
        "decide",
        "run_one",
        "--json",
        r#"{"kind":"summary","summary":"done"}"#,
    ]);
    assert!(p.flag("json").unwrap().contains("summary"));
    assert_eq!(p.pos(0), Some("run_one"));
    let p = parsed(&[
        "run", "decide", "run_one", "gate", "yes", "--reason", "fixture", "--json",
    ]);
    assert_eq!(p.flag("json"), Some(""));
    assert_eq!(p.pos(2), Some("yes"));
}
#[test]
fn structured_ask_optional_blocks_does_not_swallow_the_question() {
    let p = parsed(&["ask", "--type", "text", "--blocks", "Which direction?"]);
    assert_eq!(p.flag("blocks"), Some("step"));
    assert_eq!(p.pos(0), Some("Which direction?"));
    let p = parsed(&[
        "ask",
        "--type=text",
        "--blocks=nothing",
        "--option",
        "a",
        "--option",
        "b",
        "Which?",
    ]);
    assert_eq!(p.all("option"), vec!["a", "b"]);
    assert_eq!(p.flag("blocks"), Some("nothing"));
}
#[test]
fn every_required_run_surface_is_native() {
    for (family, verbs) in [
        (
            "run",
            &[
                "start",
                "list",
                "show",
                "answer",
                "stop",
                "retry-orchestrator",
                "sync",
                "publish",
                "cleanup",
                "auto",
                "planner",
                "budget",
                "priority",
                "pause",
                "resume",
                "seen",
                "decide",
                "choose",
                "graph",
                "submit-graph",
                "skip",
                "retry",
                "artifact",
            ][..],
        ),
        ("workflow", &["list", "validate", "add"][..]),
        ("step", &["result", "artifact", "skip", "retry"][..]),
    ] {
        for verb in verbs {
            let words = vec![family.to_string(), verb.to_string()];
            let (row, _) = find(VERBS, &words).unwrap();
            assert_eq!(row.stage, Stage::Native, "{words:?}");
        }
    }
}
