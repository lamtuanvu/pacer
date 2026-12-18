//! The usage ledger (ADR 0035), ported from `src/usage/{ledger,owner,ledger-lifecycle,claude}.ts`:
//! one file per owner under `$PACER_HOME/usage/<agent>/<owner-id>.json` holding the last good
//! reading, the owner of each account's reading, and the cleanup of the files it replaced.
//! Readings are `serde_json::Value` in the TypeScript shapes.

pub mod claude;
pub mod folders;
mod freshness_generated;
pub mod ledger;
pub mod lifecycle;
pub mod owner;

pub use claude::{claude_windows, parse_ts};
pub use ledger::{
    LedgerAgent, LedgerOwner, LedgerReading, LedgerWindow, LedgerWrite, delete_ledger, ledger_path,
    list_ledger_owners, read_ledger, sweep_ledger_tmps, write_ledger,
};
pub use lifecycle::{
    ledger_owners_in_home, prune_ledger, remove_legacy_usage_store, start_up, start_up_once,
    unlinked_ledger_owners,
};
pub use owner::{
    AccountOwner, account_owners, claude_account_owner, claude_login_owner, claude_owner,
    claude_session_owner, codex_folder_owner, local_account_folder, read_account_ledger,
    remote_codex_folder,
};

#[cfg(test)]
mod tests;
