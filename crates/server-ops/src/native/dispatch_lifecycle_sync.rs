//! Which HTTP bodies a door hands to the core unread. The S1 operations (the `dispatch.*`
//! lifecycle and the task delegation operations) are not among them: a body serde_json rejects
//! is answered natively as "body is not JSON", with the core on or off.
/// An HTTP body serde_json rejects may still be JSON to Core: `TextDecoder`
/// replaces invalid UTF-8 and drops a BOM, and `JSON.parse` accepts unpaired
/// surrogate escapes and numbers past the f64 range.
pub fn forwards_undecodable_body(op: &str) -> bool {
    op == "config.set"
        || pacer_task_ops::session_lifecycle_ops::uses_admission(op)
        || matches!(
            op,
            "terminal.list" | "terminal.create" | "terminal.rename" | "terminal.close"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_config_set_session_and_terminal_ops_forward_bodies_serde_rejects() {
        const TERMINAL: [&str; 4] = [
            "terminal.list",
            "terminal.create",
            "terminal.rename",
            "terminal.close",
        ];
        for op in ["config.set"].iter().chain(TERMINAL.iter()) {
            assert!(forwards_undecodable_body(op));
        }
        for op in [
            "dispatch.tree",
            "task.wait",
            "dispatch.submit",
            "dispatch.wait",
            "task.delegate",
            "task.retry",
        ] {
            assert!(!forwards_undecodable_body(op), "{op}");
        }
    }
}
