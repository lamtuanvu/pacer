#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use std::collections::HashMap;

const KEY: &str = "sk-test-endpoint-0123456789";

pub(super) struct FakeCards {
    pub rev: Value,
    pub managed: bool,
}

impl CardDeps for FakeCards {
    fn task(&self, _: &Ctx, id: &str) -> Result<Option<Task>, CoreError> {
        Ok((id == "t-1").then(|| Task {
            rev: self.rev.clone(),
            title: format!("ship it with {KEY}"),
            state: "running".into(),
            executor: Some("codex".into()),
        }))
    }

    fn managed(&self, _: &Ctx, _: &str) -> bool {
        self.managed
    }
}

fn ctx() -> Ctx {
    Ctx::with(
        "/home/person".into(),
        "/nonexistent".into(),
        HashMap::new(),
        1.0,
    )
}

fn card(proposal: Value, managed: bool) -> CardResult {
    let deps = FakeCards {
        rev: json!(7),
        managed,
    };
    build_card(
        &ctx(),
        &proposal,
        &deps,
        &Redactor::new(vec![KEY.into()], "/home/person".into()),
    )
}

fn note(result: CardResult) -> String {
    match result {
        CardResult::Note(note) => note,
        CardResult::Card(card) => panic!("expected a note, got {card}"),
    }
}

fn made(result: CardResult) -> Value {
    match result {
        CardResult::Card(card) => card,
        CardResult::Note(note) => panic!("expected a card, got {note}"),
    }
}

#[test]
fn an_op_outside_the_proposable_list_is_dropped() {
    for op in [
        "task.delete",
        "settings.save",
        "assistant.tool",
        "dispatch.submit2",
        "snapshot.get",
    ] {
        let text = note(card(json!({"op": op, "params": {"id": "t-1"}}), false));
        assert!(
            text.contains("is not an action the assistant can propose"),
            "{text}"
        );
    }
    // The op the model wrote is redacted and cut before it is echoed.
    let text = note(card(json!({"op": KEY}), false));
    assert!(!text.contains(KEY), "{text}");
}

#[test]
fn request_id_expect_rev_and_any_unknown_parameter_are_refused() {
    for params in [
        json!({"id": "t-1", "requestId": "r-1"}),
        json!({"id": "t-1", "expect_rev": 3}),
        json!({"id": "t-1", "extra": true}),
    ] {
        let text = note(card(json!({"op": "task.stop", "params": params}), false));
        assert_eq!(
            text,
            "A proposed task.stop action was dropped: its parameters were invalid."
        );
    }
    let text = note(card(
        json!({"op": "delegation.resume", "params": {"requestId": "x"}}),
        false,
    ));
    assert!(text.contains("parameters were invalid"), "{text}");
}

#[test]
fn a_malformed_proposal_is_dropped() {
    for proposal in [
        json!("text"),
        json!({}),
        json!({"op": 3}),
        json!({"op": "task.stop", "params": []}),
        json!({"op": "task.stop", "why": "w".repeat(601)}),
    ] {
        assert_eq!(
            note(card(proposal, false)),
            "A proposed action was dropped: it was malformed."
        );
    }
}

#[test]
fn a_task_card_carries_the_tasks_current_revision_and_redacted_text() {
    let value = made(card(
        json!({"op": "task.stop", "params": {"id": "t-1"}, "why": format!("because {KEY}")}),
        false,
    ));
    assert_eq!(value["op"], json!("task.stop"));
    assert_eq!(value["params"], json!({"id": "t-1", "expect_rev": 7}));
    assert_eq!(value["why"], json!("because [redacted]"));
    assert_eq!(value["state"], json!("pending"));
    assert!(value["id"].as_str().unwrap().starts_with("card-"));
    let text = value.to_string();
    assert!(!text.contains(KEY), "{text}");
    let keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "id", "op", "params", "title", "summary", "subject", "question", "facts", "editable",
            "why", "state"
        ]
    );
}

#[test]
fn managed_work_becomes_a_dispatch_op_and_keeps_feedback() {
    let value = made(card(
        json!({"op": "task.retry", "params": {"id": "t-1", "feedback": "try again"}}),
        true,
    ));
    assert_eq!(value["op"], json!("dispatch.retry"));
    assert_eq!(
        value["params"],
        json!({"id": "t-1", "expect_rev": 7, "feedback": "try again"})
    );
    // A plain task retry drops feedback it would silently ignore.
    let value = made(card(
        json!({"op": "task.retry", "params": {"id": "t-1", "feedback": "x"}}),
        false,
    ));
    assert_eq!(value["params"], json!({"id": "t-1", "expect_rev": 7}));
    assert_eq!(value["editable"], json!([]));
}

#[test]
fn a_missing_task_is_a_note() {
    assert_eq!(
        note(card(
            json!({"op": "task.stop", "params": {"id": "t-2"}}),
            false
        )),
        "A proposed stop action was dropped: there is no task t-2."
    );
}

#[test]
fn delegation_navigation_and_submit_cards() {
    let value = made(card(
        json!({"op": "delegation.pause", "params": {"for": "2h", "reason": "lunch"}}),
        false,
    ));
    assert_eq!(
        value["summary"],
        json!("Pause new delegation for 2 hours. Running work continues.")
    );
    for bad in ["0h", "25h", "1400m", "1d", "h"] {
        assert!(
            matches!(
                card(
                    json!({"op": "delegation.pause", "params": {"for": bad}}),
                    false
                ),
                CardResult::Note(_)
            ),
            "{bad}"
        );
    }
    assert!(matches!(
        card(
            json!({"op": "delegation.pause", "params": {"for": "1440m"}}),
            false
        ),
        CardResult::Card(_)
    ));
    let value = made(card(
        json!({"op": "navigate", "params": {"to": "task", "id": "t 1/x"}}),
        false,
    ));
    assert_eq!(value["href"], json!("#/tasks/t%201%2Fx"));
    assert!(matches!(
        card(json!({"op": "navigate", "params": {"to": "task"}}), false),
        CardResult::Note(_)
    ));
    assert!(matches!(
        card(
            json!({"op": "navigate", "params": {"to": "javascript:alert(1)"}}),
            false
        ),
        CardResult::Note(_)
    ));
    let value = made(card(
        json!({"op": "dispatch.submit", "params": {"goal": format!("use {KEY}"), "repo": "/r"}}),
        false,
    ));
    assert_eq!(value["params"]["goal"], json!("use [redacted]"));
}
