//! Tool needs (R22, `src/workflow/tool-route.ts`): a step's `needs` are a routing requirement
//! against each runner's `tools` list. One executor must advertise every need; the union across
//! runners is not enough.
use serde_json::Value;

/// The needs a step may name.
pub const NEEDS: [&str; 3] = ["browser", "desktop", "tui"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRoute {
    /// False when `needs` is empty: ordinary routing is unchanged.
    pub filtered: bool,
    /// Enabled runners whose tools include every need, in runner order.
    pub qualified: Vec<String>,
    /// Empty when unfiltered or when some runner qualifies; otherwise the needs no enabled
    /// runner lists, or every need when the tools exist only split across runners.
    pub missing: Vec<String>,
    /// Empty when unfiltered; the unverified sentence when nobody qualifies.
    pub why: String,
}

/// The sentence a prompt carries when the named tools are not on any one executor.
pub fn unverified_tools_prompt(missing: &[String]) -> String {
    if missing.is_empty() {
        return String::new();
    }
    format!(
        "No executor advertises {}; report those surfaces as unverified.",
        missing.join(", ")
    )
}

/// `routeByRunnerTools` over a strategy's runners.
pub fn route_by_runner_tools(needs: &[String], strategy: &Value) -> ToolRoute {
    let runners: Vec<&Value> = strategy["runners"]
        .as_object()
        .into_iter()
        .flat_map(|r| r.values())
        .filter(|r| r["enabled"] != false)
        .collect();
    let id = |r: &Value| r["id"].as_str().unwrap_or_default().to_owned();
    if needs.is_empty() {
        return ToolRoute {
            filtered: false,
            qualified: runners.iter().map(|r| id(r)).collect(),
            missing: Vec::new(),
            why: String::new(),
        };
    }
    let has = |runner: &Value, need: &str| {
        runner["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t == need))
    };
    let qualified: Vec<String> = runners
        .iter()
        .filter(|r| needs.iter().all(|n| has(r, n)))
        .map(|r| id(r))
        .collect();
    if !qualified.is_empty() {
        return ToolRoute {
            filtered: true,
            qualified,
            missing: Vec::new(),
            why: format!("advertises {}", needs.join(", ")),
        };
    }
    let absent: Vec<String> = needs
        .iter()
        .filter(|n| !runners.iter().any(|r| has(r, n)))
        .cloned()
        .collect();
    let missing = if absent.is_empty() {
        needs.to_vec()
    } else {
        absent
    };
    ToolRoute {
        filtered: true,
        qualified: Vec::new(),
        why: unverified_tools_prompt(&missing),
        missing,
    }
}

/// The report a task fails with when nothing qualifies: the tool decision's reason, else
/// "no executor available".
pub fn no_executor_report(route: Option<&ToolRoute>) -> String {
    route
        .map(|r| r.why.as_str())
        .filter(|why| !why.is_empty())
        .unwrap_or("no executor available")
        .to_owned()
}

/// A requested executor pins the route when it qualifies (or when no tool filter applies).
pub fn pins_request(request: Option<&str>, qualified: Option<&[String]>) -> bool {
    request.is_some_and(|r| qualified.is_none_or(|q| q.iter().any(|id| id == r)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn strategy() -> Value {
        json!({"runners": {
            "claude-code": {"id": "claude-code", "tools": ["browser"]},
            "codex": {"id": "codex", "tools": ["desktop"]},
            "off": {"id": "off", "enabled": false, "tools": ["browser", "desktop"]},
            "plain": {"id": "plain"}}})
    }

    fn needs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn no_needs_leaves_routing_unchanged() {
        let r = route_by_runner_tools(&[], &strategy());
        assert!(!r.filtered);
        assert_eq!(r.qualified, vec!["claude-code", "codex", "plain"]);
    }

    #[test]
    fn one_runner_must_advertise_every_need() {
        let r = route_by_runner_tools(&needs(&["browser"]), &strategy());
        assert_eq!(
            (r.qualified, r.why.as_str()),
            (vec!["claude-code".to_owned()], "advertises browser")
        );
        // Split across runners is not enough: every need is missing.
        let split = route_by_runner_tools(&needs(&["browser", "desktop"]), &strategy());
        assert!(split.qualified.is_empty());
        assert_eq!(split.missing, needs(&["browser", "desktop"]));
        assert_eq!(
            split.why,
            "No executor advertises browser, desktop; report those surfaces as unverified."
        );
        let absent = route_by_runner_tools(&needs(&["tui"]), &strategy());
        assert_eq!(absent.missing, needs(&["tui"]));
    }

    #[test]
    fn a_request_pins_only_when_it_qualifies() {
        let q = needs(&["codex"]);
        assert!(pins_request(Some("codex"), Some(&q)));
        assert!(!pins_request(Some("claude-code"), Some(&q)));
        assert!(pins_request(Some("claude-code"), None));
        assert!(!pins_request(None, None));
        assert_eq!(no_executor_report(None), "no executor available");
        let r = route_by_runner_tools(&needs(&["tui"]), &strategy());
        assert!(no_executor_report(Some(&r)).starts_with("No executor advertises tui"));
    }
}
