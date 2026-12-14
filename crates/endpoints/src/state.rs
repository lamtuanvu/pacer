//! `endpoints/state.json` (`src/endpoints/state.ts`): the last test result per
//! endpoint. A malformed table is an error, as in TypeScript; a missing one is
//! empty. Writes are one atomic 0600 write under the `endpoint-state` lock.

use crate::error::{EndpointError, Result};
use crate::source::check_name;
use pacer_foundation::Ctx;
use pacer_foundation::lock::{LockOptions, with_lock};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateKind {
    Ready,
    NotTested,
    NotWorking,
    KeyMissing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointState {
    pub state: StateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
}

impl EndpointState {
    pub fn not_tested() -> Self {
        Self {
            state: StateKind::NotTested,
            detail: None,
            checked_at: None,
        }
    }
}

pub fn state_path(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("endpoints").join("state.json")
}

fn load(ctx: &Ctx) -> Result<serde_json::Map<String, serde_json::Value>> {
    match std::fs::read(state_path(ctx)) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(serde_json::Value::Object(map)) => Ok(map),
            _ => Err(EndpointError::StateRead),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Map::new()),
        Err(_) => Err(EndpointError::StateRead),
    }
}

fn validated(ctx: &Ctx) -> Result<serde_json::Map<String, serde_json::Value>> {
    let map = load(ctx)?;
    for value in map.values() {
        serde_json::from_value::<EndpointState>(value.clone())
            .map_err(|_| EndpointError::StateRead)?;
    }
    Ok(map)
}

/// The saved state, or `not_tested` when there is none.
pub fn read_endpoint_state(ctx: &Ctx, name: &str) -> Result<EndpointState> {
    let map = validated(ctx)?;
    match map.get(name) {
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| EndpointError::StateRead),
        None => Ok(EndpointState::not_tested()),
    }
}

pub fn write_endpoint_state(ctx: &Ctx, name: &str, state: &EndpointState) -> Result<()> {
    check_name(name)?;
    let entry = serde_json::to_value(state).map_err(|_| EndpointError::StateWrite)?;
    with_lock(ctx, "endpoint-state", LockOptions::default(), || {
        let mut map = validated(ctx)?;
        map.insert(name.to_owned(), entry);
        let mut text = serde_json::to_string_pretty(&map).map_err(|_| EndpointError::StateWrite)?;
        text.push('\n');
        pacer_foundation::fsutil::write_private(&state_path(ctx), text.as_bytes())
            .map_err(|_| EndpointError::StateWrite)
    })
    .map_err(|_| EndpointError::Locked)?
}

/// An account write changes what was tested: reset to `not_tested`.
pub fn reset_endpoint_state(ctx: &Ctx, name: &str) -> Result<()> {
    write_endpoint_state(ctx, name, &EndpointState::not_tested())
}

/// Drop an entry (account removed). Missing is success.
pub fn remove_endpoint_state(ctx: &Ctx, name: &str) -> Result<()> {
    with_lock(ctx, "endpoint-state", LockOptions::default(), || {
        let mut map = validated(ctx)?;
        if map.remove(name).is_none() {
            return Ok(());
        }
        let mut text = serde_json::to_string_pretty(&map).map_err(|_| EndpointError::StateWrite)?;
        text.push('\n');
        pacer_foundation::fsutil::write_private(&state_path(ctx), text.as_bytes())
            .map_err(|_| EndpointError::StateWrite)
    })
    .map_err(|_| EndpointError::Locked)?
}

/// `new Date(seconds * 1000).toISOString()`: UTC with milliseconds.
#[must_use]
pub fn iso_ms(now_seconds: f64) -> String {
    let millis = (now_seconds.max(0.0) * 1000.0) as u64;
    let (days, secs) = (millis / 86_400_000, millis / 1000 % 86_400);
    // Civil date from days since 1970-01-01 (Hinnant's `civil_from_days`).
    let z = days + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60,
        millis % 1000
    )
}
