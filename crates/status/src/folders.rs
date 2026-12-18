//! Account folder resolution, ported from `src/orca/accounts.ts` (`orcaAccountHome`) and
//! `src/exec/account-folder.ts` (`defaultAccountFolder`) (B12-2). The resolution lives with the
//! usage ledger's owners (`pacer-usage-ledger`); these are the names status code has always used.

pub use pacer_usage_ledger::folders::{default_account_folder, orca_account_home};
