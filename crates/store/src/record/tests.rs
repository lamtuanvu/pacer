#![allow(clippy::unwrap_used)]
use super::*;

const RECORDS: &str = include_str!("../../tests/fixtures/ts-task-records.json");

#[test]
fn thirty_typescript_records_round_trip_through_the_typed_record() {
    let records: Vec<Value> = serde_json::from_str(RECORDS).unwrap();
    assert_eq!(records.len(), 30);
    for record in records {
        let typed = TaskRecord::from_value(record.clone()).unwrap();
        assert_eq!(typed.to_value().unwrap(), record, "{}", typed.id);
        // The textual form keeps every number's integer or double shape.
        let again: Value = serde_json::from_str(&serde_json::to_string(&typed).unwrap()).unwrap();
        assert_eq!(again, record, "{}", typed.id);
    }
}

#[test]
fn unknown_fields_and_number_shapes_survive() {
    let record = serde_json::json!({
        "id": "t-20261029-100000-a000", "rev": 3, "state": "needs_input",
        "createdAt": 1793295701.25, "brief": {"repo": "/r", "goal": "g", "extraBrief": [1]},
        "attempts": [{"startedAt": 1, "endedAt": 2.5, "exitCode": -1, "newAttemptField": null}],
        "laterSliceField": {"a": [1, 2.0]}, "kind": null
    });
    let typed = TaskRecord::from_value(record.clone()).unwrap();
    assert_eq!(typed.state, TaskState::NeedsInput);
    assert!(typed.state.settled());
    assert_eq!(typed.get("laterSliceField"), record.get("laterSliceField"));
    assert_eq!(typed.to_value().unwrap(), record);
}

#[test]
fn an_unknown_state_is_not_a_task_record() {
    let record = serde_json::json!({
        "id": "t-20261029-100000-a000", "rev": 1, "state": "paused",
        "createdAt": 1, "brief": {"repo": "/r"}, "attempts": []
    });
    assert!(TaskRecord::from_value(record).is_err());
}
