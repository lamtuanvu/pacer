//! Native assistant ops over the assistant tables in `state/tasks.db` (`src/api/ops-assistant.ts`,
//! `src/assistant/store.ts`, `src/assistant/service.ts`): status with its admission against the cached usage,
//! settings with their account and model checks, candidates, history, fork, delete and cards.
//!
//! Who may call an op is the caller-role table's to say (`pacer_server::caller_role`), asked once by the door
//! ahead of every operation; nothing here re-judges the caller. `assistant.ask`, `assistant.cancel` and
//! `assistant.summarise` run in the turn [`engine`] over a [`backend`]; [`turn`] says which still cross to the core.
//! Retention, settling of interrupted turns and pruning of conversation directories belong to the supervised
//! loop in [`housekeeping`] (an ask runs one pass first, as `startAsk` does), never to a read.
//!
//! A turn's tools are [`turn_tools`]: the read tools of [`tools`], `propose_action` cards from [`actions`], the
//! [`digest`], redaction ([`redact`], over the keys [`secrets`] reads) and the turn's `pag_` grant.
#![allow(clippy::result_large_err)]
use chrono::{Duration, LocalResult, TimeZone};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_read_model::js::stringify;
use pacer_store::{
    StoreError, TaskStore,
    assistant::{self, CardUpdate, Connection, Settings, SettingsWrite},
};
use serde_json::{Map, Value, json};
use strategy::Place;

pub mod actions;
mod admission;
pub mod backend;
pub(crate) mod backends;
mod builtin;
mod card;
pub mod digest;
pub mod engine;
pub mod executor;
pub mod housekeeping;
mod live;
pub mod owner;
pub(crate) mod params;
pub mod redact;
pub mod secrets;
pub(crate) mod strategy;
mod summarise;
pub mod tools;
pub mod turn;
pub mod turn_tools;
pub use admission::{CachedStatus, budget_view, cached_status};
pub use card::Task as CardTask;
use params::{Params, parse};

const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
const NOT_SET_UP: (&str, &str) = (
    "The assistant is not set up.",
    "Choose an account in Settings › Assistant.",
);
/// The pacer backend is the agent loop compiled into the turn [`engine`] (decision B11), so no plugin has to be
/// installed for its rows to be available: every build that answers `assistant.status` runs its turns.
pub(crate) const PACER_ENGINE: bool = true;
/// `READS_SUMMARY`.
const READS: [&str; 4] = [
    "Counts, attention items, the pacing mode and whether delegation is paused.",
    "Titles, states, executors and times of tasks, with their decisions, attempts and review state.",
    "Cached usage, pace and reset times for your accounts. It never refreshes a reading.",
    "Reviewed outcomes with sample sizes, recent activity entries, and strategy names and summaries.",
];

fn unavailable(message: &str) -> CoreError {
    CoreError::new(Code::Unavailable, message)
}

/// A stored settings row that fails the schemas: TypeScript throws on it, which is an internal error.
fn unusable_settings() -> CoreError {
    CoreError::new(Code::Internal, "Stored assistant settings are not valid.")
}

fn store_error(error: StoreError) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

fn with_db<T>(
    ctx: &Ctx,
    read: impl FnOnce(&Connection) -> Result<T, StoreError>,
) -> Result<T, CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(store_error)?;
    read(assistant::database(&mut store).map_err(store_error)?).map_err(store_error)
}

fn settings(db: &Connection) -> Result<Settings, CoreError> {
    assistant::read_settings(db)
        .map_err(store_error)?
        .ok_or_else(unusable_settings)
}

/// The process time zone: `TZ`, else the `/etc/localtime` zone name.
fn local_zone(ctx: &Ctx) -> Option<chrono_tz::Tz> {
    if let Some(name) = ctx.env.get("TZ") {
        return name.parse().ok();
    }
    if let Ok(name) = std::env::var("TZ") {
        return name.parse().ok();
    }
    let target = std::fs::read_link("/etc/localtime").ok()?;
    let target = target.to_str()?;
    let at = target.find("zoneinfo/")?;
    target[at + "zoneinfo/".len()..].parse().ok()
}

/// `new Date(now * 1000).setHours(0, 0, 0, 0) / 1000`.
fn local_midnight(now: f64, zone: chrono_tz::Tz) -> Option<f64> {
    let date = zone
        .timestamp_millis_opt((now * 1000.0).floor() as i64)
        .single()?
        .date_naive();
    let mut local = date.and_hms_opt(0, 0, 0)?;
    for _ in 0..24 * 60 {
        match zone.from_local_datetime(&local) {
            LocalResult::Single(at) | LocalResult::Ambiguous(at, _) => {
                return Some(at.timestamp() as f64);
            }
            LocalResult::None => local += Duration::minutes(1),
        }
    }
    None
}

fn not_found(message: &str) -> CoreError {
    CoreError::new(Code::NotFound, message)
}

pub fn assistant_status(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        parse("assistant.status", params)?;
        admission::status(ctx).await
    })
}

pub fn assistant_settings_get(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        parse("assistant.settings.get", params)?;
        Ok(with_db(ctx, |db| Ok(settings(db)))??.to_json())
    })
}

/// `saveSettings`: what is being saved is checked, not only what is stored. A save that says nothing of where
/// the assistant runs has nothing to check.
pub fn assistant_settings_set(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let Params::Settings(p) = parse("assistant.settings.set", params)? else {
            unreachable!("settings params")
        };
        let stored = with_db(ctx, |db| Ok(settings(db)))??;
        let (account, backend, runner) = p.place(&stored);
        let account = account.filter(|a| !a.is_empty());
        let chose =
            |value: &Option<Option<String>>| matches!(value, Some(Some(v)) if !v.is_empty());
        let model = p.model.clone().flatten().filter(|m| !m.is_empty());
        match account {
            Some(account)
                if chose(&p.account)
                    || p.runner.is_some()
                    || p.backend.is_some()
                    || model.is_some() =>
            {
                let strategy = strategy::load(ctx)?;
                let probe = Place {
                    account: Some(account.clone()),
                    backend: backend.clone(),
                    runner,
                    model: None,
                };
                if strategy::endpoint_for(ctx, &strategy, &probe).is_none() {
                    let want = if backend == "executor" {
                        "an opencode, Claude Code or Codex account"
                    } else {
                        "an endpoint account with a model"
                    };
                    return Err(
                        CoreError::new(Code::InvalidInput, format!("Choose {want}."))
                            .hint("Add one in Settings › Accounts."),
                    );
                }
                if let Some(model) = &model {
                    backends::check_model(ctx, &strategy, &account, &backend, model)?;
                }
            }
            _ if model.is_some() => {
                return Err(CoreError::new(
                    Code::InvalidInput,
                    "Choose an account before its model.",
                ));
            }
            _ => {}
        }
        match with_db(ctx, |db| assistant::write_settings(db, p))? {
            SettingsWrite::Saved(settings) => Ok(settings.to_json()),
            SettingsWrite::Conflict(rev) => {
                let mut data = Map::new();
                data.insert("rev".into(), json!(rev));
                Err(CoreError::new(
                    Code::Conflict,
                    "Assistant settings changed since you loaded them.",
                )
                .hint("Reload the settings and try again.")
                .data(data))
            }
            SettingsWrite::Unusable => Err(unusable_settings()),
        }
    })
}

pub fn assistant_candidates(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        parse("assistant.candidates", params)?;
        let strategy = strategy::load(ctx)?;
        let rows = backends::blocking(ctx, move |ctx| backends::candidates(ctx, &strategy)).await;
        Ok(json!({"accounts":rows,"reads":backends::reads()}))
    })
}

pub fn assistant_conversations(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let Params::Page { before, limit } = parse("assistant.conversations", params)? else {
            unreachable!("page params")
        };
        let page = with_db(ctx, |db| {
            assistant::conversations(db, before.unwrap_or(MAX_SAFE), limit.unwrap_or(30).min(100))
        })?;
        Ok(json!({"conversations":page}))
    })
}

pub fn assistant_conversation(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let Params::Id(id) = parse("assistant.conversation", params)? else {
            unreachable!("id params")
        };
        let id = id.unwrap_or_default();
        with_db(ctx, |db| {
            Ok(match assistant::conversation_turns(db, &id)? {
                Some(turns) => {
                    let context = assistant::conversation_context(db, &id)?;
                    let summarised = assistant::conversation_summarised(db, &id)?;
                    Some(json!({"id":id,"turns":turns,"context":context,"summarised":summarised}))
                }
                None => None,
            })
        })?
        .ok_or_else(|| not_found("Unknown conversation."))
    })
}

pub fn assistant_turn(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let Params::Id(id) = parse("assistant.turn", params)? else {
            unreachable!("id params")
        };
        with_db(ctx, |db| assistant::turn(db, &id.unwrap_or_default()))?
            .ok_or_else(|| not_found("Unknown turn."))
    })
}

pub fn assistant_delete(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let Params::Id(id) = parse("assistant.delete", params)? else {
            unreachable!("id params")
        };
        let deleted = with_db(ctx, |db| {
            let deleted = assistant::delete_conversations(db, id.as_deref())?;
            if deleted.is_some() {
                assistant::checkpoint(db);
            }
            Ok(deleted)
        })?
        .ok_or_else(|| not_found("Unknown conversation."))?;
        // The executor backend's working directory goes with its conversation.
        housekeeping::remove_dirs(ctx, id.as_deref());
        Ok(json!({"deleted":deleted}))
    })
}

pub fn assistant_fork(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let Params::Fork { id, upto } = parse("assistant.fork", params)? else {
            unreachable!("fork params")
        };
        let now = ctx.now;
        match with_db(ctx, |db| {
            assistant::fork_conversation(db, &id, upto.as_deref(), now, stringify)
        })? {
            assistant::Fork::UnknownConversation => Err(not_found("Unknown conversation.")),
            assistant::Fork::UnknownTurn => Err(not_found("Unknown turn.")),
            assistant::Fork::Forked(conversation) => Ok(json!({"conversationId":conversation})),
        }
    })
}

fn card_result(update: CardUpdate) -> Result<Value, CoreError> {
    match update {
        CardUpdate::Updated(card) => Ok(card),
        CardUpdate::UnknownTurn => Err(not_found("Unknown turn.")),
        CardUpdate::UnknownCard => Err(not_found("Unknown action card.")),
    }
}

pub fn assistant_card_record(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let Params::Card {
            turn_id,
            card_id,
            state,
            result,
        } = parse("assistant.card.record", params)?
        else {
            unreachable!("card params")
        };
        let now = ctx.now;
        let update = with_db(ctx, |db| {
            assistant::update_card(
                db,
                &turn_id,
                &card_id,
                |card| {
                    card.insert("state".into(), json!(state));
                    if let Some(result) = result {
                        card.insert("result".into(), json!(result));
                    }
                    // When the user settled the card, in whole seconds; a stale card is still open.
                    if state == "stale" {
                        card.shift_remove("decidedAt");
                    } else {
                        card.insert("decidedAt".into(), json!(now.floor() as i64));
                    }
                },
                stringify,
            )
        })?;
        card_result(update)
    })
}

/// Rebuilds a card whose task changed, with the task's current revision, and redraws its rows and question.
pub fn assistant_card_refresh(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let Params::Card {
            turn_id, card_id, ..
        } = parse("assistant.card.refresh", params)?
        else {
            unreachable!("card params")
        };
        card::refresh(ctx, &turn_id, &card_id).await
    })
}

#[cfg(test)]
mod tests;
