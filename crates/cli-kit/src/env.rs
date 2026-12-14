//! The environment a command runs in, read once at start-up. No verb reads the process
//! environment itself (command-line design, parsing rule 9).
use std::{collections::HashMap, path::PathBuf};

/// The port a service listens on when `PACER_PORT` is not set.
pub const DEFAULT_PORT: u16 = 4317;

/// Where `PACER_PORT` points the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Port {
    /// Not set: the default port, and a missing service may fall back to in-process mode.
    Default,
    /// Set to a valid port: the selected service must answer.
    Explicit(u16),
    /// Set to something that is not 1 to 65535. Any command that needs a client exits 2.
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct CliEnv {
    pub home: PathBuf,
    pub pacer_home: PathBuf,
    pub port: Port,
    pub api_inprocess: bool,
    pub role: Option<String>,
    pub work_grant: Option<String>,
    pub run_grant: Option<String>,
    pub assistant_grant: Option<String>,
    pub enforcement_token: Option<String>,
    pub enforcement_strict: bool,
    pub run_dir: Option<String>,
    pub report_token: Option<String>,
    /// The TypeScript core is part of this run (`PACER_CORE` is not off).
    pub core: bool,
    pub no_color: bool,
    pub columns: Option<usize>,
    /// Every variable, for the in-process registry's context.
    pub vars: HashMap<String, String>,
}

fn non_empty(vars: &HashMap<String, String>, key: &str) -> Option<String> {
    vars.get(key).filter(|v| !v.is_empty()).cloned()
}

impl CliEnv {
    pub fn from_process() -> Self {
        Self::from_vars(std::env::vars().collect())
    }

    pub fn from_vars(vars: HashMap<String, String>) -> Self {
        #[allow(deprecated)]
        let home = non_empty(&vars, "HOME")
            .map(PathBuf::from)
            .or_else(std::env::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));
        let pacer_home = non_empty(&vars, "PACER_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".pacer"));
        let port = match non_empty(&vars, "PACER_PORT") {
            None => Port::Default,
            Some(text) => match text.parse::<u16>() {
                Ok(port) if port != 0 && text.bytes().all(|b| b.is_ascii_digit()) => {
                    Port::Explicit(port)
                }
                _ => Port::Invalid(text),
            },
        };
        Self {
            home,
            pacer_home,
            port,
            api_inprocess: vars.get("PACER_API").is_some_and(|v| v == "inprocess"),
            role: non_empty(&vars, "PACER_ROLE"),
            work_grant: non_empty(&vars, "PACER_WORK_GRANT"),
            run_grant: non_empty(&vars, "PACER_RUN_GRANT"),
            assistant_grant: non_empty(&vars, "PACER_ASSISTANT_GRANT"),
            enforcement_token: non_empty(&vars, "PACER_ENFORCEMENT_TOKEN"),
            enforcement_strict: vars
                .get("PACER_ENFORCEMENT_MODE")
                .is_some_and(|v| v == "strict"),
            run_dir: non_empty(&vars, "PACER_RUN_DIR"),
            report_token: non_empty(&vars, "PACER_REPORT_TOKEN"),
            core: false,
            no_color: vars.contains_key("NO_COLOR"),
            columns: vars.get("COLUMNS").and_then(|v| v.parse().ok()),
            vars,
        }
    }

    /// An orchestrator turn: the role, or a run grant.
    pub fn orchestrator(&self) -> bool {
        self.role.as_deref() == Some("orchestrator") || self.run_grant.is_some()
    }

    pub fn executor(&self) -> bool {
        self.role.as_deref() == Some("executor")
    }

    /// A strict step: the enforcement credential is present and the mode is `strict`.
    pub fn strict_executor(&self) -> bool {
        self.enforcement_strict && self.enforcement_token.is_some()
    }
}
