//! Permission profile and MCP injection, as driver launch parameters.
//!
//! Coupling: the driver trait (`pacer-exec`, S1.4) and the Claude driver
//! (S1.19) take a [`DriverLaunch`]. This crate does not depend on them.

use std::fmt;

/// An environment value that never prints (grants travel by env only).
#[derive(Clone, PartialEq, Eq)]
pub struct SecretEnv {
    pub name: String,
    value: String,
}

impl SecretEnv {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
        }
    }
    /// The value, for the process layer to put in the child's environment.
    pub fn expose(&self) -> &str {
        &self.value
    }
}

impl fmt::Debug for SecretEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretEnv({}=<redacted>)", self.name)
    }
}

/// An MCP server to inject into the agent (for example `pacer mcp --assistant`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerSpec {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// Secrets live here, never in `args`.
    pub env: Vec<SecretEnv>,
}

/// The fail-closed profile: only the injected server's tools are allowed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskProfile {
    /// The one MCP server the agent may use.
    pub server: McpServerSpec,
}

impl AskProfile {
    /// Claude tool-name prefix of the allowed server (`mcp__<name>__`).
    pub fn allowed_prefix(&self) -> String {
        format!("mcp__{}__", self.server.name)
    }
    /// Allow only tools of the injected server; deny everything else.
    pub fn allows_tool(&self, tool: &str) -> bool {
        tool.starts_with(&self.allowed_prefix())
    }
}

/// What the agent may do without asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionProfile {
    /// Bypass: deny every permission request except `AskUserQuestion`.
    Autonomous,
    /// Assistant: no hooks, no instruction files, no other MCP servers.
    Ask(AskProfile),
}

/// How the driver is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    /// Through the attempt wrapper with its journal (tasks).
    Attempt,
    /// Called directly over pipes, no wrapper or journal (assistant turns).
    Direct,
}

/// Launch parameters a driver receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverLaunch {
    pub profile: PermissionProfile,
    pub mode: LaunchMode,
}

impl DriverLaunch {
    /// Task default: autonomous, through the wrapper, no MCP servers.
    pub fn autonomous() -> Self {
        Self {
            profile: PermissionProfile::Autonomous,
            mode: LaunchMode::Attempt,
        }
    }
    /// Assistant: ask profile with the injected server, direct launch.
    pub fn ask_direct(server: McpServerSpec) -> Self {
        Self {
            profile: PermissionProfile::Ask(AskProfile { server }),
            mode: LaunchMode::Direct,
        }
    }
    /// MCP servers to inject: the ask profile's one server, otherwise none.
    pub fn mcp_servers(&self) -> Vec<&McpServerSpec> {
        match &self.profile {
            PermissionProfile::Ask(p) => vec![&p.server],
            PermissionProfile::Autonomous => Vec::new(),
        }
    }
    /// Whether the tool call is allowed without asking the user.
    pub fn allows_tool(&self, tool: &str) -> bool {
        match &self.profile {
            PermissionProfile::Autonomous => true,
            PermissionProfile::Ask(p) => p.allows_tool(tool),
        }
    }
}
