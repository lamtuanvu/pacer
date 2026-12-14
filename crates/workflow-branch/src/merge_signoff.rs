//! Repository-local opt-in for engine-owned merge signoffs (`branch.ts`).
use std::path::Path;

/// Missing, malformed or non-boolean settings leave signoff disabled.
pub fn enabled(repo_top: &Path) -> bool {
    std::fs::read(repo_top.join(".pacer/workflow.json"))
        .ok()
        .and_then(|raw| pacer_js_json::WireReply::parse(&String::from_utf8_lossy(&raw)).ok())
        .is_some_and(|value| {
            value.preview().get("merge_signoff") == Some(&serde_json::Value::Bool(true))
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn only_literal_true_enables_signoff() {
        let repo = tempfile::tempdir().unwrap();
        assert!(!enabled(repo.path()));
        std::fs::create_dir(repo.path().join(".pacer")).unwrap();
        for (raw, expected) in [
            (r#"{"merge_signoff":true,"ignored":1e400}"#, true),
            (r#"{"merge_signoff":true,"ignored":"\ud800"}"#, true),
            ("{\"merge_signoff\":true}", true),
            ("{\"merge_signoff\":false}", false),
            ("{\"merge_signoff\":\"true\"}", false),
            ("{\"merge_signoff\":1}", false),
            ("{}", false),
            ("null", false),
            ("[]", false),
            ("broken", false),
        ] {
            std::fs::write(repo.path().join(".pacer/workflow.json"), raw).unwrap();
            assert_eq!(enabled(repo.path()), expected, "{raw}");
        }
        std::fs::write(
            repo.path().join(".pacer/workflow.json"),
            b"{\"merge_signoff\":true,\"ignored\":\"\x80\"}",
        )
        .unwrap();
        assert!(enabled(repo.path()));
    }
}
