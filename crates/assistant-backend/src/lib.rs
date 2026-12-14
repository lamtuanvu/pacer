//! The assistant's built-in `pacer` backend (decision B11): the Rig agent loop over an openai-compatible,
//! Anthropic or Gemini endpoint, run in the service's own process by the turn engine. It is the library form of
//! the `assistant-pacer` plugin's `assistant.reply` (`crates/assistant-pacer`), without the plugin hop: the key is
//! handed in by the host, deltas and tool calls go through [`Host`], and a cancel token stops the model request.
//!
//! The host owns everything a turn keeps: the prompt, the tools (each call goes to [`Host::tool`]), redaction,
//! cards and accounting. This crate never logs, and never puts a provider's response body or the key in an error.
mod agent;
mod budget;
mod budget_model;
mod http;

pub use agent::reply;

use serde_json::Value;
use std::{future::Future, pin::Pin, time::Duration};

/// The provider API of an endpoint account (`connection.api`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    OpenaiCompatible,
    Anthropic,
    Gemini,
}

impl Api {
    /// `connection.api` as the strategy spells it; anything else is not an API this backend speaks.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "openai-compatible" => Some(Self::OpenaiCompatible),
            "anthropic" => Some(Self::Anthropic),
            "gemini" => Some(Self::Gemini),
            _ => None,
        }
    }

    /// The provider's own base URL, when it has a well-known one (`ENDPOINT_DEFAULT_BASE_URL`).
    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            Self::OpenaiCompatible => None,
            Self::Anthropic => Some("https://api.anthropic.com"),
            Self::Gemini => Some("https://generativelanguage.googleapis.com"),
        }
    }
}

/// Where the model runs and how it is reached.
#[derive(Clone)]
pub struct Endpoint {
    pub api: Api,
    /// The account's base URL; none uses the provider default (Anthropic and Gemini only).
    pub base_url: Option<String>,
    /// The account key; none is a keyless local server (`key: none`, openai-compatible only).
    pub key: Option<String>,
}

impl std::fmt::Debug for Endpoint {
    // The key never reaches a log line, not even a debug print.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("api", &self.api)
            .field("base_url", &self.base_url)
            .field("key", &self.key.as_ref().map(|_| "[set]"))
            .finish()
    }
}

/// One tool the model may call, with the JSON Schema of its arguments.
#[derive(Clone, Debug)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

/// The turn's limits; the host has already applied its caps.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_input_tokens: u64,
    pub max_output_tokens: u64,
    pub max_tool_rounds: usize,
    pub deadline: Duration,
}

/// One model turn: the host-built prompt and the history it decided to send.
#[derive(Clone, Debug)]
pub struct Request {
    pub turn_id: String,
    pub model: String,
    pub endpoint: Endpoint,
    pub system: String,
    pub digest: String,
    pub tools: Vec<ToolDef>,
    pub history: Vec<(Role, String)>,
    pub message: String,
    pub limits: Limits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    Measured,
    Unknown,
}

impl Coverage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Measured => "measured",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub coverage: Coverage,
}

/// The model's answer and what it cost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub message: String,
    pub usage: Usage,
}

/// Why a model call failed, in a class the host can name without the provider's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorClass {
    Auth,
    RateLimited,
    Provider,
    ResponseShape,
    Transport,
    Unknown,
}

/// A turn that did not produce an answer. Every message is fixed text: never a provider body, never the key.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("The turn was cancelled.")]
    Cancelled,
    #[error("The model did not answer in time.")]
    TimedOut,
    #[error("{}", provider_message(*.0))]
    Provider(ErrorClass),
    #[error("{0}")]
    Invalid(&'static str),
}

fn provider_message(class: ErrorClass) -> &'static str {
    match class {
        ErrorClass::Auth => "The model call failed (auth).",
        ErrorClass::RateLimited => "The model call failed (rate limited).",
        ErrorClass::Provider => "The model call failed (provider error).",
        _ => "The model call failed.",
    }
}

/// What a delta carries: answer text, or an activity line such as "Calling tasks_list…".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaKind {
    Text,
    Activity,
}

pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

/// The turn engine's side of a model turn.
pub trait Host: Send + Sync + 'static {
    /// Streamed text or an activity line. Ephemeral: the host redacts it and shows it on the turn's stream only.
    fn delta(&self, kind: DeltaKind, text: &str);
    /// Run one tool call; `Ok` is the text the model reads, `Err` a refusal it reads as an error.
    fn tool<'a>(&'a self, name: &'a str, args: Value) -> ToolFuture<'a>;
}
