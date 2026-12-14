//! The Rig agent loop of one turn (the in-process port of `crates/assistant-pacer/src/reply.rs`).
use crate::budget::OutputBudget;
use crate::budget_model::BudgetedModel;
use crate::http::CompatChatModel;
use crate::{
    Api, Coverage, DeltaKind, ErrorClass, Failure, Host, Reply, Request, Role, ToolDef, Usage,
};
use rig::agent::{AgentBuilder, CancelSignal, PromptHook};
use rig::client::CompletionClient;
use rig::completion::{
    AssistantContent, CompletionError, CompletionModel, CompletionResponse, Message, Prompt,
    PromptError, ToolDefinition, Usage as RigUsage,
};
use rig::message::UserContent;
use rig::providers::gemini::completion::gemini_api_types::{
    AdditionalParameters as GeminiAdditionalParameters, GenerationConfig as GeminiGenerationConfig,
};
use rig::providers::{anthropic, gemini};
use rig::tool::server::ToolServer;
use rig::tool::{ToolDyn, ToolError};
use rig::wasm_compat::WasmBoxedFuture;
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use tokio_util::sync::CancellationToken;

/// The longest text one delta carries; longer text goes in several.
const DELTA_CHARS: usize = 4096;
/// The longest answer kept (the plugin's `message` schema cap).
const ANSWER_CHARS: usize = 200_000;

/// Answer one turn. Returns once the model answered, the deadline passed or `cancel` fired; on cancel or
/// deadline the model request is dropped (the HTTP request is aborted), so nothing keeps running or spending.
pub async fn reply(
    request: Request,
    host: Arc<dyn Host>,
    cancel: CancellationToken,
) -> Result<Reply, Failure> {
    if cancel.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    let deadline = request.limits.deadline;
    let work = run(request, host, cancel.clone());
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Failure::Cancelled),
        result = tokio::time::timeout(deadline, work) => match result {
            Ok(Ok(reply)) if cancel.is_cancelled() => {
                let _ = reply;
                Err(Failure::Cancelled)
            }
            Ok(outcome) => outcome,
            Err(_) => Err(Failure::TimedOut),
        },
    }
}

async fn run(
    request: Request,
    host: Arc<dyn Host>,
    cancel: CancellationToken,
) -> Result<Reply, Failure> {
    let model = request.model.clone();
    if model.is_empty() {
        return Err(Failure::Invalid("The assistant has no model to ask."));
    }
    let api = request.endpoint.api;
    let key = request.endpoint.key.clone().filter(|k| !k.is_empty());
    if key.is_none() && api != Api::OpenaiCompatible {
        return Err(Failure::Invalid(
            "This account needs a key, and none could be read.",
        ));
    }
    let base_url = request
        .endpoint
        .base_url
        .as_deref()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| api.default_base_url().map(str::to_owned))
        .ok_or(Failure::Invalid("The account has no base URL."))?;
    let limits = request.limits;
    let max_output = limits.max_output_tokens;
    let budget = OutputBudget::new(max_output);
    let turn = Turn {
        system: format!("{}\n\n{}", request.system, request.digest),
        host,
        cancel,
        usage_input: Arc::new(AtomicU64::new(0)),
        usage_output: budget.used.clone(),
    };
    match api {
        Api::OpenaiCompatible => {
            let completion =
                BudgetedModel::new(CompatChatModel::new(base_url, key, &model), budget);
            turn.agent(
                completion,
                &request,
                Some(json!({ "max_tokens": max_output })),
            )
            .await
        }
        Api::Anthropic => {
            let key = key.unwrap_or_default();
            let client = anthropic::ClientBuilder::new(&key)
                .base_url(&base_url)
                .build()
                .map_err(|_| Failure::Invalid("Could not set up the Anthropic client."))?;
            let completion = BudgetedModel::new(client.completion_model(&model), budget);
            turn.agent(completion, &request, None).await
        }
        Api::Gemini => {
            let key = key.unwrap_or_default();
            let client = gemini::Client::builder(&key)
                .base_url(&base_url)
                .build()
                .map_err(|_| Failure::Invalid("Could not set up the Gemini client."))?;
            // Gemini reads additional_params as AdditionalParameters, which needs a generationConfig.
            let params = serde_json::to_value(GeminiAdditionalParameters::default().with_config(
                GeminiGenerationConfig {
                    max_output_tokens: Some(max_output),
                    ..GeminiGenerationConfig::default()
                },
            ))
            .map_err(|_| Failure::Invalid("Could not encode the Gemini settings."))?;
            let completion = BudgetedModel::new(client.completion_model(&model), budget);
            turn.agent(completion, &request, Some(params)).await
        }
    }
}

struct Turn {
    system: String,
    host: Arc<dyn Host>,
    cancel: CancellationToken,
    usage_input: Arc<AtomicU64>,
    usage_output: Arc<AtomicU64>,
}

impl Turn {
    fn text(&self, text: &str) {
        for chunk in text
            .chars()
            .collect::<Vec<_>>()
            .chunks(DELTA_CHARS)
            .map(|c| c.iter().collect::<String>())
        {
            self.host.delta(DeltaKind::Text, &chunk);
        }
    }

    fn usage(&self) -> RigUsage {
        let mut usage = RigUsage::new();
        usage.input_tokens = self.usage_input.load(Ordering::SeqCst);
        usage.output_tokens = self.usage_output.load(Ordering::SeqCst);
        usage
    }

    async fn agent<M>(
        &self,
        completion: M,
        request: &Request,
        params: Option<Value>,
    ) -> Result<Reply, Failure>
    where
        M: CompletionModel + Clone + 'static,
    {
        let limits = request.limits;
        let max_output = limits.max_output_tokens;
        let rounds = Arc::new(AtomicUsize::new(0));
        let mut builder = AgentBuilder::new(completion)
            .preamble(&self.system)
            .max_tokens(max_output);
        if let Some(params) = params {
            builder = builder.additional_params(params);
        }
        let agent = if limits.max_tool_rounds > 0 && !request.tools.is_empty() {
            let handle = ToolServer::new().run();
            for tool in &request.tools {
                handle
                    .add_tool(HostTool {
                        def: tool.clone(),
                        host: self.host.clone(),
                        rounds: rounds.clone(),
                        max_rounds: limits.max_tool_rounds,
                    })
                    .await
                    .map_err(|_| Failure::Invalid("Could not set up the assistant's tools."))?;
            }
            builder.tool_server_handle(handle).build()
        } else {
            builder.build()
        };
        let mut history: Vec<Message> = request
            .history
            .iter()
            .map(|(role, text)| match role {
                Role::User => Message::user(text.as_str()),
                Role::Assistant => Message::assistant(text.as_str()),
            })
            .collect();
        let stop = Arc::new(std::sync::Mutex::new(Stop::None));
        let hook = Hook {
            host: self.host.clone(),
            cancel: self.cancel.clone(),
            max_input: limits.max_input_tokens,
            max_output,
            usage_input: self.usage_input.clone(),
            usage_output: self.usage_output.clone(),
            stop: stop.clone(),
            system_tokens: approx_tokens(&self.system),
        };
        // Room for a final text answer after the last tool round; HostTool enforces the rounds.
        let depth = limits.max_tool_rounds.saturating_add(1);
        let outcome = agent
            .prompt(request.message.as_str())
            .with_history(&mut history)
            .multi_turn(depth)
            .with_hook(hook)
            .extended_details()
            .await;
        if self.cancel.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        match outcome {
            Ok(response) => {
                self.text(&response.output);
                // Rig's total when it has one; otherwise what the hook counted.
                let usage = if response.total_usage.input_tokens > 0
                    || response.total_usage.output_tokens > 0
                {
                    response.total_usage
                } else {
                    self.usage()
                };
                Ok(answer(response.output, usage))
            }
            Err(PromptError::PromptCancelled { chat_history }) => {
                let reason = stop.lock().map(|g| *g).unwrap_or(Stop::None);
                let text = last_assistant_text(&chat_history).unwrap_or_default();
                let usage = self.usage();
                let fallback = match reason {
                    Stop::InputCap => {
                        "I stopped because this turn would exceed the input limit.".to_owned()
                    }
                    Stop::OutputCap => format!(
                        "I stopped here because I reached the {max_output}-token answer limit."
                    ),
                    Stop::None => return Err(Failure::Cancelled),
                };
                self.text(&text);
                Ok(answer(if text.is_empty() { fallback } else { text }, usage))
            }
            Err(PromptError::MaxDepthError { chat_history, .. }) => {
                let text = last_assistant_text(&chat_history).unwrap_or_default();
                self.text(&text);
                Ok(answer(text, self.usage()))
            }
            Err(error) => Err(Failure::Provider(error_class(&error))),
        }
    }
}

fn answer(message: String, usage: RigUsage) -> Reply {
    let coverage = if usage.input_tokens > 0 || usage.output_tokens > 0 {
        Coverage::Measured
    } else {
        Coverage::Unknown
    };
    Reply {
        message: message.chars().take(ANSWER_CHARS).collect(),
        usage: Usage {
            input: usage.input_tokens,
            output: usage.output_tokens,
            coverage,
        },
    }
}

/// One host tool, called through [`Host::tool`]. Implements [`ToolDyn`] directly so the host's text reaches the
/// model as it is (Rig's `Tool` adapter would JSON-encode a `String` into a quoted literal).
struct HostTool {
    def: ToolDef,
    host: Arc<dyn Host>,
    /// Shared by every tool of the turn.
    rounds: Arc<AtomicUsize>,
    max_rounds: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Refused(String);

impl ToolDyn for HostTool {
    fn name(&self) -> String {
        self.def.name.clone()
    }

    fn definition(&self, _prompt: String) -> WasmBoxedFuture<'_, ToolDefinition> {
        let def = ToolDefinition {
            name: self.def.name.clone(),
            description: self.def.description.clone(),
            parameters: self.def.parameters.clone(),
        };
        Box::pin(async move { def })
    }

    fn call(&self, args: String) -> WasmBoxedFuture<'_, Result<String, ToolError>> {
        Box::pin(async move {
            let used = self.rounds.fetch_add(1, Ordering::SeqCst);
            if used >= self.max_rounds {
                return Err(ToolError::ToolCallError(Box::new(Refused(format!(
                    "stopped after {} tool rounds",
                    self.max_rounds
                )))));
            }
            self.host
                .delta(DeltaKind::Activity, &format!("Using {}…", self.def.name));
            let args: Value = serde_json::from_str(&args).map_err(ToolError::JsonError)?;
            self.host
                .tool(&self.def.name, args)
                .await
                .map_err(|refusal| ToolError::ToolCallError(Box::new(Refused(refusal))))
        })
    }
}

fn last_assistant_text(history: &[Message]) -> Option<String> {
    history.iter().rev().find_map(|m| match m {
        Message::Assistant { content, .. } => {
            let texts: Vec<_> = content
                .iter()
                .filter_map(|c| match c {
                    AssistantContent::Text(t) => Some(t.text.as_str()),
                    _ => None,
                })
                .collect();
            (!texts.is_empty()).then(|| texts.join("\n"))
        }
        _ => None,
    })
}

/// A provider failure's class, from Rig's typed error: the HTTP status that `CompatChatModel` carries as data
/// (`status <code>`), else the provider's own error type token (Anthropic, Gemini). The text itself is never kept
/// (bodies can hold keys), and digits elsewhere in it (a URL's port) never decide the class.
fn error_class(error: &PromptError) -> ErrorClass {
    match error {
        PromptError::CompletionError(error) => completion_class(error),
        _ => ErrorClass::Unknown,
    }
}

fn completion_class(error: &CompletionError) -> ErrorClass {
    match error {
        CompletionError::HttpError(_) => ErrorClass::Transport,
        CompletionError::JsonError(_) | CompletionError::ResponseError(_) => {
            ErrorClass::ResponseShape
        }
        CompletionError::ProviderError(text) => match status_of(text) {
            Some(status) => status_class(status),
            None => token_class(text),
        },
        _ => ErrorClass::Unknown,
    }
}

/// The status `CompatChatModel` reports: exactly `status <code>`.
fn status_of(text: &str) -> Option<u16> {
    let code = text.strip_prefix("status ")?;
    (code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()))
        .then(|| code.parse().ok())
        .flatten()
}

fn status_class(status: u16) -> ErrorClass {
    match status {
        401 | 403 => ErrorClass::Auth,
        429 => ErrorClass::RateLimited,
        500..=599 => ErrorClass::Provider,
        _ => ErrorClass::Unknown,
    }
}

/// The error type a provider names in its body (`rate_limit_error`, `RESOURCE_EXHAUSTED`, ...).
fn token_class(text: &str) -> ErrorClass {
    let has = |tokens: &[&str]| tokens.iter().any(|t| text.contains(t));
    if has(&["rate_limit_error", "RESOURCE_EXHAUSTED"]) {
        ErrorClass::RateLimited
    } else if has(&[
        "authentication_error",
        "permission_error",
        "UNAUTHENTICATED",
        "PERMISSION_DENIED",
    ]) {
        ErrorClass::Auth
    } else if has(&["overloaded_error", "api_error", "UNAVAILABLE", "INTERNAL"]) {
        ErrorClass::Provider
    } else {
        ErrorClass::Unknown
    }
}

fn approx_tokens(text: &str) -> u64 {
    text.len().div_ceil(4) as u64
}

fn estimate_message_tokens(message: &Message) -> u64 {
    match message {
        Message::User { content } => content.iter().map(estimate_user_content).sum(),
        Message::Assistant { content, .. } => content
            .iter()
            .map(|c| match c {
                AssistantContent::Text(t) => approx_tokens(&t.text),
                AssistantContent::ToolCall(tc) => {
                    approx_tokens(&tc.function.name)
                        + approx_tokens(&tc.function.arguments.to_string())
                }
                AssistantContent::Reasoning(r) => {
                    r.reasoning.iter().map(|s| approx_tokens(s)).sum()
                }
            })
            .sum(),
    }
}

fn estimate_user_content(c: &UserContent) -> u64 {
    match c {
        UserContent::Text(t) => approx_tokens(&t.text),
        UserContent::ToolResult(tr) => tr
            .content
            .iter()
            .map(|part| match part {
                rig::message::ToolResultContent::Text(t) => approx_tokens(&t.text),
                _ => 0,
            })
            .sum(),
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    None,
    InputCap,
    OutputCap,
}

/// Activity lines for tool calls, the input and output caps, and the host's cancel.
#[derive(Clone)]
struct Hook {
    host: Arc<dyn Host>,
    cancel: CancellationToken,
    max_input: u64,
    max_output: u64,
    usage_input: Arc<AtomicU64>,
    usage_output: Arc<AtomicU64>,
    stop: Arc<std::sync::Mutex<Stop>>,
    system_tokens: u64,
}

impl Hook {
    fn halt(&self, why: Stop, signal: &CancelSignal) {
        if let Ok(mut stop) = self.stop.lock() {
            *stop = why;
        }
        signal.cancel();
    }
}

impl<M> PromptHook<M> for Hook
where
    M: CompletionModel,
{
    fn on_tool_call(
        &self,
        tool_name: &str,
        _args: &str,
        cancel_sig: CancelSignal,
    ) -> impl Future<Output = ()> + Send {
        let hook = self.clone();
        let name = tool_name.to_owned();
        async move {
            if hook.cancel.is_cancelled() {
                cancel_sig.cancel();
                return;
            }
            hook.host
                .delta(DeltaKind::Activity, &format!("Calling {name}…"));
        }
    }

    fn on_completion_call(
        &self,
        prompt: &Message,
        history: &[Message],
        cancel_sig: CancelSignal,
    ) -> impl Future<Output = ()> + Send {
        let hook = self.clone();
        let estimated = self.system_tokens
            + history.iter().map(estimate_message_tokens).sum::<u64>()
            + estimate_message_tokens(prompt);
        async move {
            if hook.cancel.is_cancelled() {
                cancel_sig.cancel();
            } else if estimated > hook.max_input {
                hook.halt(Stop::InputCap, &cancel_sig);
            } else if hook.usage_output.load(Ordering::SeqCst) >= hook.max_output {
                hook.halt(Stop::OutputCap, &cancel_sig);
            }
        }
    }

    fn on_completion_response(
        &self,
        _prompt: &Message,
        response: &CompletionResponse<M::Response>,
        cancel_sig: CancelSignal,
    ) -> impl Future<Output = ()> + Send {
        let hook = self.clone();
        let (input, output) = (response.usage.input_tokens, response.usage.output_tokens);
        async move {
            hook.usage_input.fetch_add(input, Ordering::SeqCst);
            let total = hook.usage_output.fetch_add(output, Ordering::SeqCst) + output;
            if hook.cancel.is_cancelled() {
                cancel_sig.cancel();
            } else if total >= hook.max_output {
                hook.halt(Stop::OutputCap, &cancel_sig);
            }
        }
    }

    fn on_tool_result(
        &self,
        _tool_name: &str,
        _args: &str,
        _result: &str,
        cancel_sig: CancelSignal,
    ) -> impl Future<Output = ()> + Send {
        let cancel = self.cancel.clone();
        async move {
            if cancel.is_cancelled() {
                cancel_sig.cancel();
            }
        }
    }
}

#[cfg(test)]
#[path = "agent_tests.rs"]
mod tests;
