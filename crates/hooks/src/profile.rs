//! Permission profile and MCP injection, as driver launch parameters.
//!
//! Coupling: the driver trait (`pacer-exec`, S1.4) and the drivers (S1.19-21)
//! take a [`DriverLaunch`]. The profile is driver-neutral: Claude, Codex and
//! ACP each map it in their own driver (for Claude, tools are named
//! `mcp__<server>__<tool>`; Codex and ACP match the server and tool).

use std::fmt;

/// Invalid profile input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileError {
    /// Server name is empty, contains `__`, or has characters outside
    /// `[A-Za-z0-9_-]`.
    BadServerName(String),
    /// Tool name is empty or contains `__` or characters outside `[A-Za-z0-9_-]`.
    BadToolName(String),
    /// An ask profile needs at least one tool.
    NoTools,
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadServerName(n) => write!(f, "invalid MCP server name {n:?}"),
            Self::BadToolName(n) => write!(f, "invalid tool name {n:?}"),
            Self::NoTools => write!(f, "ask profile needs at least one tool"),
        }
    }
}
impl std::error::Error for ProfileError {}

fn valid_ident(s: &str) -> bool {
    !s.is_empty()
        && !s.contains("__")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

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
    name: String,
    pub command: String,
    pub args: Vec<String>,
    /// Secrets live here, never in `args`.
    pub env: Vec<SecretEnv>,
}

impl McpServerSpec {
    pub fn new(
        name: impl Into<String>,
        command: impl Into<String>,
        args: Vec<String>,
        env: Vec<SecretEnv>,
    ) -> Result<Self, ProfileError> {
        let name = name.into();
        if !valid_ident(&name) {
            return Err(ProfileError::BadServerName(name));
        }
        Ok(Self {
            name,
            command: command.into(),
            args,
            env,
        })
    }
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// The isolation an ask-mode turn must run under. Every field is fixed to the
/// fail-closed value by [`AskIsolation::default`]; [`AskProfile`] only exposes
/// it read-only, so a launch cannot loosen it. Drivers must honor each item
/// and S1.19-21 tests must check them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AskIsolation {
    /// Permission mode `dontAsk`: anything not allowed is denied, never asked.
    pub dont_ask: bool,
    /// No hooks run.
    pub disable_hooks: bool,
    /// No setting sources, instruction files or slash commands.
    pub no_setting_sources: bool,
    /// Only the injected MCP server (strict MCP config).
    pub strict_mcp: bool,
    /// Minimal child environment (plus the server's own env).
    pub minimal_env: bool,
    /// The turn runs in an empty run directory.
    pub empty_run_dir: bool,
}

impl Default for AskIsolation {
    fn default() -> Self {
        Self {
            dont_ask: true,
            disable_hooks: true,
            no_setting_sources: true,
            strict_mcp: true,
            minimal_env: true,
            empty_run_dir: true,
        }
    }
}

/// The fail-closed profile: only the exact listed tools of the injected
/// server are allowed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskProfile {
    server: McpServerSpec,
    allowed_tools: Vec<String>,
    isolation: AskIsolation,
}

impl AskProfile {
    /// `allowed_tools` are exact tool names of `server` (without prefix).
    pub fn new(server: McpServerSpec, allowed_tools: Vec<String>) -> Result<Self, ProfileError> {
        if allowed_tools.is_empty() {
            return Err(ProfileError::NoTools);
        }
        if let Some(bad) = allowed_tools.iter().find(|t| !valid_ident(t)) {
            return Err(ProfileError::BadToolName(bad.clone()));
        }
        Ok(Self {
            server,
            allowed_tools,
            isolation: AskIsolation::default(),
        })
    }
    pub fn server(&self) -> &McpServerSpec {
        &self.server
    }
    pub fn server_name(&self) -> &str {
        self.server.name()
    }
    pub fn allowed_tools(&self) -> &[String] {
        &self.allowed_tools
    }
    pub fn isolation(&self) -> AskIsolation {
        self.isolation
    }
    /// Driver-neutral check: is `tool` of MCP server `server` allowed?
    pub fn allows(&self, server: &str, tool: &str) -> bool {
        server == self.server.name() && self.allowed_tools.iter().any(|t| t == tool)
    }
    /// Claude naming: `mcp__<server>__<tool>`, exact match. A name that does
    /// not split cleanly is denied.
    pub fn allows_claude_tool(&self, full: &str) -> bool {
        let Some(rest) = full.strip_prefix("mcp__") else {
            return false;
        };
        match rest.split_once("__") {
            Some((server, tool)) => self.allows(server, tool),
            None => false,
        }
    }
}

/// What the agent may do without asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionProfile {
    /// Bypass permissions: tools run without prompting. A permission request
    /// that still reaches the driver is denied, except `AskUserQuestion`,
    /// which the driver routes to the user. Injects no MCP servers.
    Autonomous,
    /// Assistant: fail-closed, see [`AskIsolation`].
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
    pub fn ask_direct(profile: AskProfile) -> Self {
        Self {
            profile: PermissionProfile::Ask(profile),
            mode: LaunchMode::Direct,
        }
    }
    /// MCP servers to inject: the ask profile's one server, otherwise none.
    pub fn mcp_servers(&self) -> Vec<&McpServerSpec> {
        match &self.profile {
            PermissionProfile::Ask(p) => vec![p.server()],
            PermissionProfile::Autonomous => Vec::new(),
        }
    }
    /// Whether a Claude tool runs without a permission prompt: always under
    /// `Autonomous` (bypass mode), exact allowlist only under `Ask`.
    pub fn allows_without_prompt(&self, claude_tool: &str) -> bool {
        match &self.profile {
            PermissionProfile::Autonomous => true,
            PermissionProfile::Ask(p) => p.allows_claude_tool(claude_tool),
        }
    }
}
