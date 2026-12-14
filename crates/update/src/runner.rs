//! Shared update orchestration. Effects are explicit so stage/restart tests cannot reach the
//! real installation, service manager or a network feed.
use crate::{
    compare_versions,
    feed::{self, Channel},
    options::Options,
};
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const STEPS: [&str; 5] = [
    "Download",
    "Verify",
    "Replace",
    "Refresh integrations",
    "Restart",
];
pub type Progress<'a> = dyn FnMut(&str, &str, Option<&str>) -> Result<(), String> + 'a;

pub trait Effects {
    fn manifest(&mut self, base: Option<&str>, version: &str) -> Result<(), String>;
    fn download(&mut self, base: Option<&str>, version: &str) -> Result<(), String>;
    fn replace(&mut self, version: &str) -> Result<(PathBuf, PathBuf), String>;
    fn refresh(&mut self, path: &Path) -> Result<String, String>;
    fn restart(&mut self, path: &Path, version: &str) -> Result<bool, String>;
    fn restart_warning(&self) -> Option<&str> {
        None
    }
    fn restart_summary(&self) -> Option<&str> {
        None
    }
}

fn migration_note(ctx: &Ctx) -> String {
    let Ok((path, _)) = pacer_config::strategy::strategy_path(&ctx.pacer_home) else {
        return String::new();
    };
    if !path.exists() {
        return String::new();
    }
    match pacer_config::config_writes::ensure_migrated(&ctx.pacer_home) {
        Ok(_) => String::new(),
        Err(e) => format!("\nWARNING: could not migrate strategy: {e}"),
    }
}

pub fn preflight(ctx: &Ctx) -> Result<(), String> {
    if ctx.env.get("PACER_ROLE").is_some_and(|v| v == "executor")
        || ctx
            .env
            .get("PACER_WORK_GRANT")
            .is_some_and(|v| !v.is_empty())
    {
        return Err("upgrades are not allowed from a delegated task".into());
    }
    if [
        "PACER_ENFORCEMENT_TOKEN",
        "PACER_RUN_GRANT",
        "PACER_ASSISTANT_GRANT",
    ]
    .iter()
    .any(|key| ctx.env.get(*key).is_some_and(|v| !v.is_empty()))
        || ctx
            .env
            .get("PACER_ROLE")
            .is_some_and(|v| v == "orchestrator")
    {
        return Err("upgrades are not allowed from a delegated task".into());
    }
    if let Some(manager) = crate::update_manager(ctx) {
        return Err(manager.message);
    }
    Ok(())
}

pub fn check_report(ctx: &Ctx, o: &Options, current: &str) -> String {
    let c = crate::check::check_for_update(ctx, true, o.base.as_deref());
    let latest = c.as_ref().and_then(|c| c.latest.as_deref());
    let available = latest.is_some_and(|v| compare_versions(v, current) > 0);
    let error = c.as_ref().map_or(&Value::Null, |c| &c.error);
    let mut data = json!({"current":current,"latest":latest,"available":available,"plugin":null});
    if !error.is_null() {
        data["error"] = error.clone();
    }
    if c.is_none() {
        data["disabled"] = true.into();
    }
    if o.json {
        return data.to_string();
    }
    let note = if available {
        format!(
            "update available: {current} -> {}. Run: pacer update",
            latest.unwrap_or("")
        )
    } else if let Some(e) = error.as_str() {
        format!("Update check failed: {e}")
    } else if c.is_none() {
        "Update checking disabled".into()
    } else {
        "No update available".into()
    };
    format!(
        "Current: pacer {current}\nLatest: {}\n{note}",
        latest.unwrap_or("unknown")
    )
}

pub fn run(
    ctx: &Ctx,
    o: &Options,
    current: &str,
    effects: &mut dyn Effects,
    progress: &mut Progress<'_>,
) -> Result<String, String> {
    if !o.check {
        preflight(ctx)?;
        let guard = pacer_install::guard::Guard::new(
            pacer_install::guard::RealInstall::of_account().map_err(|e| e.to_string())?,
            false,
        );
        guard
            .check_path(&ctx.pacer_home, "write update state")
            .map_err(|e| e.to_string())?;
    }
    let raw = o.base.as_deref().or_else(|| {
        ctx.env
            .get("PACER_RELEASE_BASE")
            .filter(|b| !b.is_empty())
            .map(String::as_str)
    });
    let base = raw.map(feed::normalize_base).transpose()?;
    if !o.check {
        progress("Download", "running", None)?;
    }
    let (target, warning) = match &o.to {
        Some(v) => (v.clone(), None),
        None => (if o.check {
            feed::latest_for
        } else {
            feed::latest_for_apply
        })(
            base.as_deref(),
            if crate::update_channel_is_nightly(ctx) {
                Channel::Nightly
            } else {
                Channel::Stable
            },
        )?,
    };
    let warning = warning.map_or(String::new(), |e| format!("\nWARNING: {e}"));
    let cmp = compare_versions(&target, current);
    if o.to.is_none() && cmp <= 0 {
        if !o.check {
            progress("Download", "passed", None)?;
            for step in &STEPS[1..] {
                progress(step, "skipped", Some("Already up to date"))?;
            }
        }
        return Ok(format!(
            "pacer {current} is up to date{}{}{}",
            if cmp == 0 {
                String::new()
            } else {
                format!(" (latest release: {target})")
            },
            if o.check {
                String::new()
            } else {
                migration_note(ctx)
            },
            warning
        ));
    }
    if o.check && cmp == 0 {
        return Ok(format!("pacer {current} is already installed"));
    }
    effects.manifest(base.as_deref(), &target)?;
    if o.check {
        // runUpdate's explicit-target report uses installManager, whereas the API's
        // update.check separately reports the recorded installation owner.
        let exec = ctx
            .env
            .get("PACER_BIN")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok());
        let hint = exec
            .and_then(|p| crate::install_manager(ctx, &p, crate::update_channel_is_nightly(ctx)))
            .map(|m| m.message);
        let suffix = hint.map_or_else(
            || {
                if cmp > 0 {
                    format!(
                        "\nrun: pacer update{}",
                        o.to.as_ref()
                            .map_or(String::new(), |v| format!(" --to {v}"))
                    )
                } else {
                    format!("; run pacer update --to {target} to downgrade")
                }
            },
            |h| format!("\n{h}"),
        );
        return Ok(format!(
            "{}{suffix}{warning}",
            if cmp > 0 {
                format!("update available: {current} -> {target}")
            } else {
                format!("{target} is older than the installed {current}")
            }
        ));
    }
    effects.download(base.as_deref(), &target)?;
    progress("Download", "passed", None)?;
    progress("Verify", "running", None)?;
    progress("Verify", "passed", None)?;
    progress("Replace", "running", None)?;
    let (path, backup) = effects.replace(&target)?;
    progress("Replace", "passed", None)?;
    // Best effort, as in the TS updater: the swap already succeeded.
    let _ = pacer_foundation::fsutil::write_private(
        &ctx.pacer_home.join("setup-health.required"),
        b"1\n",
    );
    progress("Refresh integrations", "running", None)?;
    let mut refresh = if o.no_reinstall {
        String::new()
    } else {
        effects
            .refresh(&path)
            .unwrap_or_else(|e| format!("WARNING: could not refresh integrations: {e}"))
    };
    let migration = migration_note(ctx);
    if !migration.is_empty() {
        if refresh.is_empty() {
            refresh.push_str(migration.trim_start_matches('\n'));
        } else {
            refresh.push_str(&migration);
        }
    }
    progress(
        "Refresh integrations",
        if o.no_reinstall { "skipped" } else { "passed" },
        None,
    )?;
    let service = if o.no_restart {
        progress("Restart", "skipped", Some(&target))?;
        String::new()
    } else {
        progress("Restart", "running", Some(&target))?;
        match effects.restart(&path, &target) {
            Ok(true) if effects.restart_warning().is_some() => {
                let warning = effects.restart_warning().unwrap_or("");
                progress("Restart", "skipped", Some(warning))?;
                format!("\nWARNING: {warning}")
            }
            Ok(true) => {
                progress("Restart", "passed", Some(&target))?;
                format!(
                    "\nrestarted pacer serve{}",
                    effects
                        .restart_summary()
                        .map_or(String::new(), |s| format!("\n{s}"))
                )
            }
            Ok(false) => {
                progress("Restart", "skipped", Some("Service was not restarted"))?;
                String::new()
            }
            Err(e) => {
                progress("Restart", "skipped", Some(&e))?;
                format!("\nWARNING: could not restart pacer serve: {e}")
            }
        }
    };
    Ok(format!(
        "updated pacer {current} -> {target}\nbinary: {}\nprevious binary: {}{}{service}{warning}",
        path.display(),
        backup.display(),
        if refresh.is_empty() {
            refresh
        } else {
            format!("\n{refresh}")
        }
    ))
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
