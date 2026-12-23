//! Hello body builder and core build descriptor shared by the HTTP and stdio doors.
use crate::core_secrets;
use serde_json::Value;
use std::collections::HashMap;
use std::io;
use tokio::sync::OnceCell;

/// Generated from the TypeScript hello body; the parity test catches drift.
/// Two fields are never in the generated file. `pacer` changes with every
/// release, so it is package.json's version, which the TypeScript hello reports
/// too (`pkg.version`), even when the build was given another one. The
/// body's `coreBuild` describes the running core, so it comes from the core
/// itself, once per connection.
pub fn hello_body(core_build: Option<&Value>) -> io::Result<Value> {
    let bodies: Value = serde_json::from_str(include_str!("stdio_hello.json"))?;
    let Value::Object(fields) = &bodies["v3"] else {
        return Err(io::Error::other("stdio_hello.json has no hello body"));
    };
    let mut ordered = serde_json::Map::new();
    if let Some(build) = core_build {
        ordered.insert("coreBuild".into(), build.clone());
    }
    for (key, value) in fields {
        ordered.insert(key.clone(), value.clone());
        // TypeScript sends `pacer` right after the protocol version.
        if key == "protocol" {
            ordered.insert("pacer".into(), env!("PACER_PACKAGE_VERSION").into());
        }
    }
    Ok(Value::Object(ordered))
}

/// The caller's scope. The core refuses every verb but a few under these, the descriptor flag
/// included; the descriptor says nothing about the caller, so that one call goes without them.
const CALLER_SCOPE: [&str; 3] = ["PACER_WORK_GRANT", "PACER_RUN_GRANT", "PACER_ROLE"];

/// The core's build descriptor, read with `--pacer-component-descriptor` on first use.
pub struct CoreBuild<'a> {
    /// False in core-off mode: there is no core to ask, so the descriptor is absent.
    pub enabled: bool,
    /// The core answers hello itself (scoped work or a forwarding override).
    pub forward_hello: bool,
    pub program: &'a str,
    pub prefix: &'a [String],
    pub env: &'a HashMap<String, String>,
    pub value: OnceCell<Option<Value>>,
}
impl CoreBuild<'_> {
    pub async fn get(&self) -> Option<&Value> {
        self.value
            .get_or_init(|| async {
                if !self.enabled {
                    return None;
                }
                // A hung core must not hold hello and every request behind it.
                let mut command = tokio::process::Command::new(self.program);
                command
                    .args(self.prefix)
                    .arg("--pacer-component-descriptor")
                    .envs(self.env)
                    .env_remove(core_secrets::ANNOUNCE_ENV)
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::inherit())
                    .kill_on_drop(true);
                for name in CALLER_SCOPE {
                    command.env_remove(name);
                }
                let output =
                    tokio::time::timeout(std::time::Duration::from_secs(2), command.output()).await;
                match output {
                    Ok(Ok(output)) if output.status.success() => {
                        serde_json::from_slice::<Value>(&output.stdout).ok()
                    }
                    _ => {
                        eprintln!("pacer: core build descriptor unavailable");
                        None
                    }
                }
            })
            .await
            .as_ref()
    }
}

/// The one accepted protocol. Protocol 2 was removed (S8.2); the message names v3 so a
/// client written for the old default learns what to send.
pub const REMOVED_PROTOCOL_2: &str =
    "protocol 2 (v2) was removed; use protocol 3 (v3): send hello with {\"protocol\":3}";
pub const NEEDS_PROTOCOL_3: &str = "protocol must be 3 (v3)";
/// Sent for any request that arrives before a successful hello.
pub const NEEDS_HELLO: &str = "send hello with protocol 3 (v3) first; protocol 2 (v2) was removed";

pub fn hello_version(params: Option<&Value>) -> Result<u8, &'static str> {
    let params = params.filter(|value| !value.is_null());
    let protocol = match params {
        None => None,
        Some(Value::Object(map)) => map.get("protocol").filter(|value| !value.is_null()),
        _ => return Err("hello params must be an object"),
    };
    match protocol {
        Some(Value::Number(number)) if number.as_f64() == Some(3.0) => Ok(3),
        Some(Value::Number(number)) if number.as_f64() == Some(2.0) => Err(REMOVED_PROTOCOL_2),
        _ => Err(NEEDS_PROTOCOL_3),
    }
}
