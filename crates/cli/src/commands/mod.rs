//! Native command implementations. Each returns a `CmdResult` for the write rule.

use crate::client::{ApiError, Client, ConnectOpts};
use pacer_foundation::Ctx;
use std::{collections::HashMap, path::PathBuf};

pub mod api;
pub mod ask;
pub mod delegate;
pub mod delegation;
pub mod executor;
pub mod hosts;
pub mod limits;
pub mod route;
pub mod tasks;
pub mod transport;
pub mod watch;

pub type Env = HashMap<String, String>;

/// Build an explicit context from the connection environment (never process env).
pub fn ctx(env: &Env) -> Ctx {
    let home = env
        .get("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let pacer_home = env
        .get("PACER_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".pacer"));
    Ctx::with(
        home,
        pacer_home,
        env.clone(),
        pacer_foundation::ctx::unix_now(),
    )
}

pub fn connect(env: &Env, opts: ConnectOpts) -> Result<Client, ApiError> {
    Client::connect(&ctx(env), opts)
}

/// `explain` (`src/cli.ts:152-158`) for API errors: `pacer: <message>`.
pub fn explain(error: &ApiError) -> String {
    format!("pacer: {}", error.message)
}
