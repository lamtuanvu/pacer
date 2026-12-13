//! `account.add` for a Claude or Codex account (`add` in `src/core/accounts.ts`): a validated
//! strategy edit first, then the 0700 home folder, rolled back if the folder cannot be made.
use crate::{
    js::{account_name, expand_home, resolve},
    params::Subscription,
    remove::{HINT, edit_error, load_error, refuse},
    telemetry,
};
use pacer_config::{
    config_writes::{edit, ensure_migrated},
    strategy::{StrategyError, load_strategy},
};
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Value, json};
use std::{os::unix::fs::DirBuilderExt, os::unix::fs::PermissionsExt, path::Path};

/// What `add` leaves for the caller: the new account's folder and a migration note, if any.
pub(crate) struct Added {
    pub name: String,
    pub migrated: Option<Value>,
    pub diff: String,
}

fn make_home(folder: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
}

pub(crate) fn add(ctx: &Ctx, p: &Subscription) -> Result<Added, CoreError> {
    let home = &ctx.pacer_home;
    let migrated = ensure_migrated(home).map_err(load_error)?;
    let s = load_strategy(home).map_err(load_error)?;
    if !account_name(&p.name) {
        return Err(refuse(
            "account name must contain lowercase letters, digits and hyphens",
        ));
    }
    if s["accounts"].get(&p.name).is_some() {
        return Err(refuse(format!("account {} already exists", p.name)));
    }
    let folder = match &p.home {
        Some(home) => expand_home(home, &ctx.home),
        None => resolve(&ctx.home.join(format!(".{}-{}", p.kind, p.name))),
    };
    if folder.exists() {
        return Err(refuse("account home already exists; choose a new folder"));
    }
    let folder_text = folder.to_string_lossy().into_owned();
    // Validate before creating a folder; the edit writes no bytes on refusal.
    let diff = edit(home, |doc, _| {
        doc.add_mapping_entry(
            "accounts",
            &p.name,
            &json!({"kind": p.kind, "home": folder_text}),
        )
        .map_err(|e| StrategyError::Other(e.to_string()))
    })
    .map_err(edit_error)?;
    if let Err(e) = make_home(&folder) {
        edit(home, |doc, _| {
            doc.remove_mapping_entry("accounts", &p.name)
                .map_err(|e| StrategyError::Other(e.to_string()))
        })
        .map_err(edit_error)?;
        return Err(CoreError::new(
            pacer_foundation::api::Code::InvalidInput,
            format!("{e}: mkdir '{folder_text}'"),
        )
        .hint(HINT));
    }
    if p.kind == "claude"
        && let Ok(updated) = load_strategy(home)
    {
        // Account creation still succeeds when passive telemetry cannot be configured.
        let _ = telemetry::ensure_managed_claude_status_line(ctx, &updated["accounts"][&p.name]);
    }
    Ok(Added {
        name: p.name.clone(),
        migrated,
        diff,
    })
}
