//! Built-in and external terminal opener (`src/terminal/open.ts`).
#![allow(clippy::result_large_err)]
use pacer_foundation::{Ctx, api::{Code, CoreError}};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenTarget {
    Auto,
    Orca,
    Terminal,
    Tmux,
    Builtin,
}

pub struct TerminalRequest {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub title: String,
    pub target: OpenTarget,
    pub worktree: Option<PathBuf>,
    pub request_id: Option<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct Opened {
    pub opened: bool,
    pub target: &'static str,
    pub command: String,
    #[serde(rename = "terminalId", skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
}

pub trait TerminalOpener: Send + Sync {
    fn open<'a>(
        &'a self,
        ctx: &'a Ctx,
        request: TerminalRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Opened, CoreError>> + Send + 'a>>;
}

pub struct NativeTerminalOpener;

impl TerminalOpener for NativeTerminalOpener {
    fn open<'a>(
        &'a self,
        ctx: &'a Ctx,
        request: TerminalRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Opened, CoreError>> + Send + 'a>> {
        Box::pin(async move { open_admitted(ctx, request).await })
    }
}

pub async fn open(ctx: &Ctx, argv: Vec<String>, title: String, app: bool) -> Result<Value, CoreError> {
    let request = TerminalRequest {
        argv,
        env: BTreeMap::new(),
        title,
        target: if app { OpenTarget::Builtin } else { OpenTarget::Auto },
        worktree: None,
        request_id: None,
    };
    let opened = NativeTerminalOpener.open(ctx, request).await?;
    Ok(serde_json::to_value(opened).map_err(|error| CoreError::new(Code::Internal, error.to_string()))?)
}

async fn open_admitted(ctx: &Ctx, request: TerminalRequest) -> Result<Opened, CoreError> {
    if request.argv.is_empty() {
        return Err(CoreError::new(Code::InvalidInput, "terminal command is empty"));
    }
  if request.target == OpenTarget::Builtin {
        return open_builtin(ctx, request).await;
    }
    for name in request.env.keys() {
        if !name
            .chars()
            .enumerate()
            .all(|(index, ch)| {
                if index == 0 {
                    ch.is_ascii_alphabetic() || ch == '_'
                } else {
                    ch.is_ascii_alphanumeric() || ch == '_'
                }
            })
        {
            return Err(CoreError::new(
                Code::InvalidInput,
                "invalid environment variable name",
            ));
        }
    }
    Ok(Opened {
        opened: false,
        target: "none",
        command: shell_command(&request.argv),
        terminal_id: None,
    })
}

async fn open_builtin(ctx: &Ctx, request: TerminalRequest) -> Result<Opened, CoreError> {
    let request_id = request
        .request_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let title = request.title.clone();
    let cwd = ctx.home.to_string_lossy().into_owned();
    let presented = crate::terminals::create_action_terminal(
        ctx,
        &request_id,
        &title,
        &cwd,
        request.argv.clone(),
        Some(request.env),
    )
    .await?;
    Ok(Opened {
        opened: true,
        target: "builtin",
        command: shell_command(&request.argv),
        terminal_id: presented["id"].as_str().map(str::to_owned),
    })
}

fn shell_command(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| {
            if arg.bytes().all(|b| b.is_ascii_alphanumeric() || b"_/.:=@%+-".contains(&b)) {
                arg.clone()
            } else {
                format!("'{}'", arg.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}