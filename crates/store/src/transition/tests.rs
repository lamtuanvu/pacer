#![allow(clippy::unwrap_used)]
//! Table-level checks; the store-level test per row is in `tests/transitions.rs`.
use super::*;

#[test]
fn every_variant_has_exactly_one_row_and_a_unique_name() {
    let all = [
        Transition::Create,
        Transition::Reserve,
        Transition::Refallback,
        Transition::Refuse,
        Transition::RefuseLimit,
        Transition::Requeue,
        Transition::Settle,
        Transition::Stop,
        Transition::StopForced,
        Transition::ResumeTurn,
        Transition::OwnerRestart,
        Transition::Reattach,
        Transition::SessionFail,
        Transition::SessionResume,
        Transition::StepStart,
        Transition::StepStop,
        Transition::StepHold,
        Transition::StepAsk,
        Transition::StepConflictAccept,
        Transition::AgentCheckFail,
        Transition::OrcaSettle,
        Transition::Annotate,
    ];
    assert_eq!(all.len(), TABLE.len());
    for t in all {
        assert_eq!(TABLE.iter().filter(|r| r.transition == t).count(), 1);
        assert_eq!(t.row().transition, t);
    }
    let mut names: Vec<_> = TABLE.iter().map(|r| r.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), TABLE.len());
}

#[test]
fn s1_and_the_owned_workflow_rows_are_enabled() {
    for row in TABLE {
        let expected = row.owner == "S1"
            || row.owner == "all"
            || row.owner == "S5.8"
            || matches!(
                row.transition,
                Transition::StepStart
                    | Transition::StepAsk
                    | Transition::StepConflictAccept
                    | Transition::AgentCheckFail
            );
        assert_eq!(row.enabled, expected, "{}", row.name);
    }
    assert!(Transition::ResumeTurn.row().enabled);
}

#[test]
fn refused_pairs_have_no_enabled_row() {
    for (from, to) in [
        ("queued", "done"),
        ("done", "running"),
        ("failed", "running"),
        ("needs_input", "partial"),
        // Only the named `owner_restart` revives stopped work.
        ("stopped", "queued"),
        // Only the named `resume_turn` requeues settled work (S1.11).
        ("done", "queued"),
        ("failed", "queued"),
        ("partial", "queued"),
        ("limit", "queued"),
        ("needs_input", "queued"),
        // Only the named `agent_check_fail` turns settled work partial.
        ("done", "partial"),
    ] {
        let error = Transition::infer(Some(from), to).unwrap_err();
        assert!(
            matches!(
                error,
                StoreError::StateChanged {
                    transition: None,
                    ..
                }
            ),
            "{from} -> {to}: {error:?}"
        );
        assert_eq!(error.to_string(), "task state changed");
    }
}

#[test]
fn an_unknown_target_state_is_refused_even_as_annotate() {
    assert!(Transition::infer(Some("unknown"), "unknown").is_err());
    assert!(
        Transition::Annotate
            .check(Some("running"), "unknown")
            .is_err()
    );
}

#[test]
fn a_named_row_refuses_a_pair_it_does_not_list() {
    assert!(Transition::Reserve.check(Some("queued"), "running").is_ok());
    assert!(Transition::Reserve.check(Some("running"), "done").is_err());
    assert!(Transition::Create.check(Some("queued"), "queued").is_err());
    assert!(Transition::Create.check(None, "done").is_err());
    for from in ["done", "failed", "limit", "needs_input"] {
        assert!(
            Transition::AgentCheckFail
                .check(Some(from), "partial")
                .is_ok()
        );
    }
    for from in ["queued", "running", "stopped"] {
        assert!(
            Transition::AgentCheckFail
                .check(Some(from), "partial")
                .is_err()
        );
    }
}

#[test]
fn only_annotate_is_not_durable() {
    for row in TABLE {
        assert_eq!(
            row.transition.durable(),
            row.transition != Transition::Annotate
        );
    }
}
