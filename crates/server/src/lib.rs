//! Client protocol transports and native operation dispatch.
pub use pacer_mcp as mcp;
pub mod caller_role;
mod http_bridges;
pub use pacer_server_ops::native;
mod plugin_observations;

pub fn run_stdio_blocking(
    core: Option<Vec<String>>,
    env: std::collections::HashMap<String, String>,
) -> i32 {
    pacer_core_stdio::run_stdio_blocking(core, env, caller_role::door_check)
}

pub async fn run_stdio(
    core: Option<Vec<String>>,
    env: std::collections::HashMap<String, String>,
) -> i32 {
    pacer_core_stdio::run_stdio(core, env, caller_role::door_check).await
}

pub mod serve;

pub use serve::{run_serve, run_serve_blocking};

pub mod messaging_hook;

pub mod mcp_server;
