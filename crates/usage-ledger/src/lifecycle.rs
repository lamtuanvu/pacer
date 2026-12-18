//! Ledger lifecycle (`src/usage/ledger-lifecycle.ts`): pruning files no account reads, removing the
//! pre-ledger usage files, and counting readings that belong to no account.

use crate::freshness_generated::EVIDENCE_PRUNE_AFTER_S;
use crate::ledger::{LedgerAgent, delete_ledger, list_ledger_owners, read_ledger};
use crate::owner::account_owners;
use pacer_foundation::Ctx;
use serde_json::Value;
use std::collections::HashSet;

fn key(agent: LedgerAgent, id: &str) -> String {
    format!("{}/{id}", agent.as_str())
}

fn owners_of<'a>(
    ctx: &Ctx,
    accounts: impl Iterator<Item = &'a Value>,
    hosts: &Value,
    keep: &mut HashSet<String>,
) {
    for account in accounts {
        for owner in account_owners(ctx, account, hosts) {
            keep.insert(key(owner.agent, &owner.owner.id));
        }
    }
}

/// Every ledger owner some account of a strategy file under the pacer home (active or not) reads.
pub fn ledger_owners_in_home(ctx: &Ctx) -> HashSet<String> {
    let mut keep = HashSet::new();
    let mut paths = vec![ctx.pacer_home.join("strategy.yaml")];
    if let Ok(entries) = std::fs::read_dir(ctx.pacer_home.join("strategies")) {
        let mut named: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
            .collect();
        named.sort();
        paths.extend(named);
    }
    for path in paths {
        // A missing or invalid strategy does not block removing true orphans.
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(strategy) = pacer_config::strategy::validate_strategy_text(&text, &path) else {
            continue;
        };
        if let Some(accounts) = strategy["accounts"].as_object() {
            owners_of(ctx, accounts.values(), &strategy["hosts"], &mut keep);
        }
    }
    keep
}

/// Delete ledger files no configured account reads once their reading is a week old: a login that
/// reported usage but is not an account, the owner of a removed account, or one an edit left behind.
/// A reading belongs to its owner, so nothing deletes it earlier. Returns what was removed.
pub fn prune_ledger(ctx: &Ctx, read_only: bool, keep: &HashSet<String>) -> Vec<String> {
    if read_only {
        return Vec::new();
    }
    let mut removed = Vec::new();
    for agent in LedgerAgent::ALL {
        for id in list_ledger_owners(ctx, agent) {
            if keep.contains(&key(agent, &id)) {
                continue;
            }
            if read_ledger(ctx, agent, &id)
                .is_some_and(|reading| ctx.now - reading.captured_at < EVIDENCE_PRUNE_AFTER_S)
            {
                continue;
            }
            delete_ledger(ctx, read_only, agent, &id);
            removed.push(key(agent, &id));
        }
    }
    removed
}

/// The pre-ledger usage files: the usage store, the remote Codex cache and the Claude rate-limit
/// caches. Nothing reads them any more, and the default Claude cache could hold another login's figures.
pub fn remove_legacy_usage_store(ctx: &Ctx, read_only: bool) {
    if read_only {
        return;
    }
    let _ = std::fs::remove_dir_all(ctx.pacer_home.join("state").join("usage"));
    let cache = ctx.pacer_home.join("cache");
    let _ = std::fs::remove_dir_all(cache.join("remote-usage"));
    let Ok(entries) = std::fs::read_dir(&cache) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // /^claude-rate-limits(\..+)?\.json$/
        let legacy = name == "claude-rate-limits.json"
            || name
                .strip_prefix("claude-rate-limits.")
                .and_then(|rest| rest.strip_suffix(".json"))
                .is_some_and(|middle| !middle.is_empty());
        if legacy {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Ledger owners that hold a reading but belong to no configured account, by agent kind.
pub fn unlinked_ledger_owners(ctx: &Ctx, keep: &HashSet<String>) -> Vec<(LedgerAgent, String)> {
    LedgerAgent::ALL
        .into_iter()
        .flat_map(|agent| {
            list_ledger_owners(ctx, agent)
                .into_iter()
                .filter(move |id| !keep.contains(&key(agent, id)))
                .map(move |id| (agent, id))
        })
        .collect()
}

/// What `startServer` does at start: sweep temp files, drop the pre-ledger files, and prune the
/// ledger files no account reads. Each on its own: an old file that cannot be deleted must not stop
/// the prune, on this start or the next.
pub fn start_up(ctx: &Ctx, now_ms: f64) {
    super::ledger::sweep_ledger_tmps(ctx, now_ms);
    remove_legacy_usage_store(ctx, false);
    let at = Ctx {
        now: now_ms / 1000.0,
        ..ctx.clone()
    };
    prune_ledger(&at, false, &ledger_owners_in_home(&at));
}

/// [`start_up`] once per pacer home in this process: the service's first usage tick runs it, so the
/// native service does at start what `startServer` does for the TypeScript one.
pub fn start_up_once(ctx: &Ctx) {
    use std::sync::{Mutex, OnceLock};
    static DONE: OnceLock<Mutex<HashSet<std::path::PathBuf>>> = OnceLock::new();
    let first = DONE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(ctx.pacer_home.clone());
    if first {
        start_up(ctx, ctx.now * 1000.0);
    }
}
