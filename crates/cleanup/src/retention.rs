//! R56 and the daily maintenance: archive settled tasks past `task_retention_days`, expire
//! unclaimed attachment drafts, and trim the task change log.
//!
//! The archive itself (staging, signatures, restore) lives in `pacer-store` (`task.prune`,
//! `task.restore`); this module is the daily caller. The scheduler provides the cadence and
//! single-flight, so no timer state is kept here.
use pacer_config::strategy::{StrategyError, load_strategy};
use pacer_foundation::Ctx;
use pacer_store::{PruneResult, attachments, owner};
use serde_json::Value;

/// Default retention in days; 0 turns archiving off.
pub const DEFAULT_RETENTION_DAYS: i64 = 14;

pub fn retention_days(ctx: &Ctx) -> Result<i64, String> {
    match load_strategy(&ctx.pacer_home) {
        Ok(strategy) => {
            let days = strategy.get("taskRetentionDays");
            Ok(days
                .and_then(Value::as_i64)
                .or_else(|| days.and_then(Value::as_f64).map(|n| n as i64))
                .unwrap_or(DEFAULT_RETENTION_DAYS))
        }
        Err(StrategyError::Missing(_)) => Ok(DEFAULT_RETENTION_DAYS),
        Err(error) => Err(error.to_string()),
    }
}

/// Deletes change-log rows older than `keep_days` or beyond the newest `keep_rows` rows
/// (`pruneTaskChanges`, 7 days and 100,000 rows by default). Returns the rows removed.
pub fn prune_task_changes(ctx: &Ctx, keep_days: f64, keep_rows: i64) -> Result<usize, String> {
    let cutoff = ctx.now - keep_days * 86_400.0;
    owner::write(&ctx.pacer_home, move |store| {
        let db = store.connection()?;
        let boundary: Option<i64> = db
            .query_row(
                "SELECT seq FROM task_changes ORDER BY seq DESC LIMIT 1 OFFSET ?1",
                [(keep_rows - 1).max(0)],
                |r| r.get(0),
            )
            .ok();
        Ok(match boundary {
            Some(seq) => db.execute(
                "DELETE FROM task_changes WHERE at < ?1 OR seq < ?2",
                (cutoff, seq),
            )?,
            None => db.execute("DELETE FROM task_changes WHERE at < ?1", [cutoff])?,
        })
    })
    .map_err(|e| e.to_string())
}

/// What one daily run did.
#[derive(Debug, Default)]
pub struct Maintenance {
    pub changes_pruned: usize,
    pub drafts_expired: usize,
    /// Archiving was left to the next run: a workflow run is live and could hold a task.
    pub archive_skipped: bool,
    pub archived: Option<PruneResult>,
}

/// The daily run: the change log is trimmed independently of retention, so a failing retention
/// sweep cannot let it grow. Unclaimed drafts expire, then settled tasks are archived.
pub fn maintain(ctx: &Ctx) -> Result<Maintenance, String> {
    let mut done = Maintenance::default();
    match prune_task_changes(ctx, 7.0, 100_000) {
        Ok(n) => done.changes_pruned = n,
        Err(error) => eprintln!("pacer: task change log prune failed: {error}"),
    }
    let now = ctx.now;
    done.drafts_expired = owner::write(&ctx.pacer_home, move |store| {
        attachments::expire_drafts(store, now)
            .map_err(|e| pacer_store::StoreError::Io(std::io::Error::other(e.message)))
    })
    .map_err(|e| e.to_string())?;
    let days = retention_days(ctx)?;
    // A workflow review may hold a task the archive would move; the store's archive does not
    // know the workflow tables yet, so a live run defers the whole archive.
    if days > 0 && pacer_store::read_only::workflow_involved(&ctx.pacer_home, None).unwrap_or(true)
    {
        done.archive_skipped = true;
        return Ok(done);
    }
    let home_now = ctx.now;
    done.archived = Some(
        owner::write(&ctx.pacer_home, move |store| {
            store.prune(days, false, home_now)
        })
        .map_err(|e| e.to_string())?,
    );
    Ok(done)
}
