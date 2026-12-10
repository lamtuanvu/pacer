//! Driver support and exclusions (R38, R11, R23, R28a).
//!
//! Every attempt runs through an `AgentDriver` over a structured protocol. A runner whose agent
//! has none, or whose backend this build lacks, is excluded with a fixed message and never
//! silently run another way. `HostRunner` is local only in S1: runners on a host are excluded.
use serde_json::{Value, json};

/// Cursor is ACP-listed, but its argv is unverified until S1.21 records it.
pub const CURSOR_ACP_VERIFIED: bool = false;

pub const AGY_UNSUPPORTED: &str =
    "agy has no structured agent protocol; not available in this build";
pub const CURSOR_UNVERIFIED: &str = "cursor ACP not verified in this build";
pub const ORCA_UNAVAILABLE: &str = "orca backend not available in this build";
pub const REMOTE_UNAVAILABLE: &str = "remote hosts not available";

/// The structured protocol an agent speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Claude,
    CodexAppServer,
    Acp,
}

/// The protocol a driver speaks for an agent, `None` when it has none.
pub fn protocol_for(agent: &str) -> Option<Protocol> {
    match agent {
        "claude-code" => Some(Protocol::Claude),
        "codex" => Some(Protocol::CodexAppServer),
        "opencode" | "grok" | "cursor" => Some(Protocol::Acp),
        _ => None,
    }
}

/// Where a runner runs. Only [`LocalHost`] exists in S1; a remote host arrives with its own
/// implementation of this trait.
pub trait HostRunner {
    /// Why a runner on `alias` cannot take work, or `None` when it can.
    fn exclusion(&self, alias: &str) -> Option<String>;
}

/// The local machine: it has no hosts, so every host is refused.
pub struct LocalHost;

impl HostRunner for LocalHost {
    fn exclusion(&self, _: &str) -> Option<String> {
        Some(REMOTE_UNAVAILABLE.to_owned())
    }
}

/// Why this build cannot run the runner, or `None`. Order: remote host, orca backend, then the
/// agent's protocol.
pub fn runner_exclusion(
    strategy: &Value,
    runner: &Value,
    hosts: &dyn HostRunner,
) -> Option<String> {
    if let Some(alias) = runner["host"].as_str().filter(|h| !h.is_empty()) {
        return hosts.exclusion(alias);
    }
    let account = &strategy["accounts"][runner["account"].as_str().unwrap_or("")];
    if account["source"] == "orca" || crate::runner::truthy(&account["orcaAccount"]) {
        return Some(ORCA_UNAVAILABLE.to_owned());
    }
    match runner["agent"].as_str().unwrap_or("") {
        "agy" => Some(AGY_UNSUPPORTED.to_owned()),
        "cursor" if !CURSOR_ACP_VERIFIED => Some(CURSOR_UNVERIFIED.to_owned()),
        _ => None,
    }
}

/// Every excluded runner id with its reason, in strategy order.
pub fn unsupported_runners(strategy: &Value, hosts: &dyn HostRunner) -> Vec<(String, String)> {
    strategy["runners"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(id, runner)| {
            runner_exclusion(strategy, runner, hosts).map(|why| (id.clone(), why))
        })
        .collect()
}

/// Sets `unavailableReason` on provider rows the build cannot run, as `route` does for
/// remote exclusions: the ranking reports them as excluded. An existing reason wins.
pub fn mark_unsupported(strategy: &Value, providers: &mut [Value], hosts: &dyn HostRunner) {
    for provider in providers {
        let id = provider["id"].as_str().unwrap_or("").to_owned();
        let Some(runner) = crate::runner::resolve_runner(strategy, &id) else {
            continue;
        };
        if provider
            .get("unavailableReason")
            .is_some_and(|r| !r.is_null())
        {
            continue;
        }
        if let Some(why) = runner_exclusion(strategy, runner, hosts) {
            provider["unavailableReason"] = json!(why);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strategy() -> Value {
        json!({
            "accounts": {"o": {"name": "o", "kind": "claude", "source": "orca", "orcaAccount": "w"},
                "c": {"name": "c", "kind": "codex"}},
            "runners": {
                "agy": {"id": "agy", "agent": "agy", "account": "c"},
                "cursor": {"id": "cursor", "agent": "cursor", "account": "c"},
                "claude-code": {"id": "claude-code", "agent": "claude-code", "account": "o"},
                "codex": {"id": "codex", "agent": "codex", "account": "c"},
                "codex@box": {"id": "codex@box", "agent": "codex", "account": "c", "host": "box"},
                "opencode": {"id": "opencode", "agent": "opencode", "account": "c"}}
        })
    }

    #[test]
    fn each_unsupported_runner_gets_its_own_message() {
        let found = unsupported_runners(&strategy(), &LocalHost);
        let text = |id: &str| found.iter().find(|(i, _)| i == id).map(|(_, w)| w.as_str());
        assert_eq!(text("agy"), Some(AGY_UNSUPPORTED));
        assert_eq!(text("cursor"), Some(CURSOR_UNVERIFIED));
        assert_eq!(text("claude-code"), Some(ORCA_UNAVAILABLE));
        assert_eq!(text("codex@box"), Some("remote hosts not available"));
        assert_eq!(text("codex"), None);
        assert_eq!(text("opencode"), None);
        assert_eq!(protocol_for("grok"), Some(Protocol::Acp));
        assert_eq!(protocol_for("agy"), None);
    }

    #[test]
    fn marking_keeps_an_earlier_reason() {
        let mut providers = vec![
            json!({"id": "agy"}),
            json!({"id": "codex"}),
            json!({"id": "cursor", "unavailableReason": "account folder not found"}),
        ];
        mark_unsupported(&strategy(), &mut providers, &LocalHost);
        assert_eq!(providers[0]["unavailableReason"], AGY_UNSUPPORTED);
        assert!(providers[1].get("unavailableReason").is_none());
        assert_eq!(
            providers[2]["unavailableReason"],
            "account folder not found"
        );
    }
}
