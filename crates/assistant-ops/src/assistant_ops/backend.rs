//! The seam between the turn engine and a backend that answers a turn. The engine builds the prompt, runs every
//! tool call (through [`TurnIo::tool`]), redacts and keeps everything; a backend only talks to the model.
//!
//! [`super::builtin`] is the `pacer` backend (the Rig loop in process). The executor backend (ask mode on the
//! Claude, Codex and ACP drivers) implements the same trait in S6.A4: it asks for a `pag_` grant
//! ([`Backend::needs_grant`]), resumes [`Call::session`], and reports context figures and models as [`Fact`]s.
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::Value;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub use pacer_assistant_backend::Role;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The turn's limits after the host's caps.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_input_tokens: u64,
    pub max_output_tokens: u64,
    pub max_tool_rounds: u32,
    pub deadline: Duration,
}

/// One backend call: a question's, with its tools, or a summary's, without.
pub struct Call {
    pub conversation_id: String,
    pub turn_id: String,
    /// The account the turn runs on, and the runner and model the settings chose when it started.
    pub account: String,
    pub runner: Option<String>,
    pub model: Option<String>,
    pub system: String,
    pub digest: String,
    /// Offer the read tools and `propose_action`.
    pub tools: bool,
    pub history: Vec<(Role, String)>,
    pub message: String,
    /// The backend's own resume handle for this conversation, when it has one on this account.
    pub session: Option<String>,
    /// Whether the conversation has turns before this one.
    pub prior_turns: bool,
    pub limits: Limits,
    /// The turn's `pag_` token, for a backend whose tools are called from another process. Never log it.
    pub grant: Option<String>,
}

/// What a backend call came to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub message: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    /// `measured`, `partial` or `unknown`.
    pub coverage: String,
    /// A resume handle for the next turn.
    pub session: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delta {
    /// Answer text.
    Text,
    /// An activity line ("Calling tasks_list…").
    Activity,
    /// The run streamed text that is not the answer (a retried resume): drop it.
    Reset,
}

/// Something the backend learned about the turn on the side.
#[derive(Clone, Debug, PartialEq)]
pub enum Fact {
    /// The answer is final; the turn's tools and grant may end now.
    Answered,
    /// A driver permission decision, recorded even when it is denied.
    Permission { tool: String, allowed: bool },
    /// A continuity or availability notice for the user.
    Notice(String),
    /// The backend's own context figure.
    Context { used: f64, max: f64 },
    /// The models the account offers, as its CLI listed them (untrusted).
    Models(Vec<Value>),
    /// A secret the backend read for this call (the account key): the turn redacts it from then on.
    Secret(Secret),
}

/// A secret value whose debug print never shows it.
#[derive(Clone, PartialEq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

pub type ToolFuture<'a> = BoxFuture<'a, Result<String, String>>;

/// The engine's side of a backend call.
pub trait TurnIo: Send + Sync {
    /// Transient driver frames for the native canary judge. Never persist raw frames or secrets.
    fn protocol(&self, _message: &Value) {}
    fn delta(&self, kind: Delta, text: &str);
    fn fact(&self, fact: Fact);
    /// Run one tool call under the turn; `Err` is a refusal the model reads.
    fn tool<'a>(&'a self, name: &'a str, args: Value) -> ToolFuture<'a>;
}

/// A backend that answers turns.
pub trait Backend: Send + Sync {
    /// Whether its tools are called from outside this process, so the turn needs a `pag_` grant.
    fn needs_grant(&self) -> bool;
    /// Whether it reports its own context figure (then the engine never estimates one).
    fn reports_context(&self) -> bool;
    /// Answer one call. Cancelling `cancel` must stop it, and every process it started, promptly.
    fn reply<'a>(
        &'a self,
        ctx: &'a Ctx,
        call: Call,
        io: Arc<dyn TurnIo>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Outcome, CoreError>>;
}
