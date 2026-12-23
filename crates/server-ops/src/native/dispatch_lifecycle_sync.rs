//! Which HTTP bodies a door hands to the core unread. With the core off none: every operation
//! answers a body serde_json rejects as "body is not JSON". With the core on the `dispatch.*`
//! lifecycle and the task delegation operations still hand it to the core (S1-X9): the core
//! reads it as JSON and answers its own validation text, which the native service cannot match.
/// An HTTP body serde_json rejects may still be JSON to Core: `TextDecoder`
/// replaces invalid UTF-8 and drops a BOM, and `JSON.parse` accepts unpaired
/// surrogate escapes and numbers past the f64 range.
pub fn forwards_undecodable_body(op: &str) -> bool {
    !pacer_foundation::core_off::is_off()
        && (op == "config.set"
            || pacer_dispatch_ops::lifecycle_ops::LIFECYCLE_OPS.contains(&op)
            || pacer_task_ops::task_delegation_ops::is_delegation_op(op)
            || pacer_task_ops::session_lifecycle_ops::uses_admission(op)
            || matches!(
                op,
                "terminal.list" | "terminal.create" | "terminal.rename" | "terminal.close"
            ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_config_set_session_terminal_and_core_on_s1_ops_forward_bodies_serde_rejects() {
        const TERMINAL: [&str; 4] = [
            "terminal.list",
            "terminal.create",
            "terminal.rename",
            "terminal.close",
        ];
        for op in ["config.set"].iter().chain(TERMINAL.iter()) {
            assert!(forwards_undecodable_body(op));
        }
        for op in ["dispatch.tree", "task.wait"] {
            assert!(!forwards_undecodable_body(op), "{op}");
        }
        // With the core on (these tests run with it on) the S1 lifecycle and delegation ops forward.
        for op in [
            "dispatch.submit",
            "dispatch.wait",
            "task.delegate",
            "task.retry",
        ] {
            assert!(forwards_undecodable_body(op), "{op}");
        }
    }
}
