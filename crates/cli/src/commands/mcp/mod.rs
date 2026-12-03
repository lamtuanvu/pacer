use pacer_mcp::{Backend, BackendFuture, McpServer, Mode};
use serde_json::Value;
use std::collections::HashMap;

pub struct CliBackend {
    mode: Mode,
    instance: String,
}

impl CliBackend {
    pub fn new(mode: Mode, instance: impl Into<String>) -> Self {
        Self {
            mode,
            instance: instance.into(),
        }
    }
}

impl Backend for CliBackend {
    fn call(&self, _name: &str, _arguments: Value) -> BackendFuture<'_> {
        Box::pin(async { Ok(Value::Null) })
    }
}

pub fn mcp(args: &[String], env: &HashMap<String, String>) -> i32 {
    if !args.is_empty() && args != ["--assistant"] {
        eprintln!("usage: pacer mcp [--assistant]");
        return 2;
    }
    let mode = if env.get("PACER_WORK_GRANT").is_some() {
        Mode::Grant
    } else {
        Mode::Planner
    };
    let backend = CliBackend::new(mode, "mcp/stdio");
    let server = match McpServer::new(mode, "0.20.1", backend) {
        Ok(s) => s,
        Err(_) => return 1,
    };
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(_) => return 1,
    };
    let _ = rt.block_on(async {
        let stdin = tokio::io::BufReader::new(tokio::io::stdin());
        pacer_mcp::run_stdio(server, stdin, tokio::io::stdout()).await
    });
    0
}


#[cfg(test)]
mod tests;
