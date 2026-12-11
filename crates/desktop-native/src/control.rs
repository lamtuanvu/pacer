//! Native control socket messages (`ota/control.rs` on the desktop and helper side,
//! `helloSchema`/`requestSchema` in `src/update/desktop/native-provider.ts` on the service side).
//!
//! The service speaks first with a `challenge`; the peer answers `hello` (echoing the challenge
//! nonce and naming its role); the service answers `registered` with fresh session and client
//! ids. Every later request carries that session id and a sequence that counts up from 1.
use crate::ProcessIdentity;
use crate::adapter::Binding;
use crate::peer::Role;
use crate::validate::{hash, identifier, integer, only_keys};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// The private socket of one service: `<root>/<first 32 hex of sha256(home\nport\nuid)>.sock`,
/// with `root` normally `/private/tmp/pacer-native-<uid>` (`socket_path` in `ota/control.rs`).
pub fn socket_path(root: &Path, home: &Path, port: u16, uid: u32) -> std::io::Result<PathBuf> {
    if port == 0 {
        return Err(std::io::Error::other("native socket port"));
    }
    let home = home.canonicalize()?;
    let home = home
        .to_str()
        .ok_or_else(|| std::io::Error::other("native socket home"))?;
    let digest = Sha256::digest(format!("{home}\n{port}\n{uid}").as_bytes());
    let key: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(root.join(format!("{}.sock", &key[..32])))
}

/// The production socket root of `uid`.
pub fn runtime_root(uid: u32) -> PathBuf {
    PathBuf::from(format!("/private/tmp/pacer-native-{uid}"))
}

pub fn challenge(nonce: &str, service: &ProcessIdentity, version: &str, port: u16) -> Value {
    json!({"schema":1,"kind":"challenge","nonce":nonce,"service":service,"version":version,"port":port})
}

pub fn registered(
    nonce: &str,
    session_id: &str,
    client_id: &str,
    service_version: &str,
    installation: Option<&Value>,
) -> Value {
    json!({
        "schema": 1,
        "kind": "registered",
        "nonce": nonce,
        "sessionId": session_id,
        "clientId": client_id,
        "serviceVersion": service_version,
        "installation": installation,
    })
}

/// A peer's hello, already checked against `helloSchema`.
#[derive(Clone, Debug, PartialEq)]
pub struct Hello {
    pub role: Role,
    pub version: String,
    pub nonce: String,
    pub challenge: String,
    /// A desktop launch ticket (`LaunchTicket` in `ota/control.rs`), shape-checked.
    pub ticket: Option<Value>,
    /// An adoption reconnect plan (S4.13 checks its meaning).
    pub adoption: Option<Value>,
}

fn process(value: &Value) -> bool {
    only_keys(value, &["pid", "bootId", "birth"])
        && value["pid"].as_u64().is_some_and(|n| n > 0 && integer(n))
        && value["bootId"].as_str().is_some_and(|s| !s.is_empty())
        && value["birth"].as_str().is_some_and(|s| !s.is_empty())
}

fn launch_ticket(value: &Value) -> bool {
    let keys = [
        "schema",
        "installationId",
        "transactionId",
        "launchId",
        "nativeSessionId",
        "nonce",
        "service",
        "serviceVersion",
        "desktopVersion",
        "protocol",
    ];
    only_keys(value, &keys)
        && value["schema"] == json!(1)
        && value["protocol"] == json!(3)
        && ["installationId", "transactionId", "nativeSessionId"]
            .iter()
            .all(|k| value[*k].as_str().is_some_and(identifier))
        && value["launchId"].as_str().is_some_and(hash)
        && value["nonce"] == value["launchId"]
        && process(&value["service"])
        && value["serviceVersion"].is_string()
        && value["desktopVersion"].is_string()
}

pub fn parse_hello(value: &Value) -> Option<Hello> {
    let keys = [
        "schema",
        "kind",
        "role",
        "version",
        "nonce",
        "challenge",
        "ticket",
        "adoption",
    ];
    if !only_keys(value, &keys) || value["schema"] != json!(1) || value["kind"] != json!("hello") {
        return None;
    }
    let role = match value["role"].as_str()? {
        "desktop" => Role::Desktop,
        "helper" => Role::Helper,
        _ => return None,
    };
    let version = value["version"]
        .as_str()
        .filter(|s| !s.is_empty())?
        .to_owned();
    let nonce = value["nonce"].as_str().filter(|s| hash(s))?.to_owned();
    let challenge = value["challenge"].as_str().filter(|s| hash(s))?.to_owned();
    let ticket = value.get("ticket").cloned();
    if ticket.as_ref().is_some_and(|t| !launch_ticket(t)) {
        return None;
    }
    let adoption = value.get("adoption").cloned();
    if adoption.as_ref().is_some_and(|a| !a.is_object()) {
        return None;
    }
    Some(Hello {
        role,
        version,
        nonce,
        challenge,
        ticket,
        adoption,
    })
}

/// A request after `registered`, checked against `requestSchema`.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub kind: String,
    pub session_id: String,
    pub sequence: u64,
    /// The validated `binding`, for the kinds that carry one.
    pub binding: Option<Binding>,
    /// The whole frame, for the authority's typed reads.
    pub body: Map<String, Value>,
}

/// Which role may send a request kind. `None`: either (heartbeat).
pub fn request_role(kind: &str) -> Option<Role> {
    match kind {
        "heartbeat" => None,
        "op" | "snapshot" | "subscribe-events" | "desktop-ready" | "effect-ack" => {
            Some(Role::Desktop)
        }
        _ => Some(Role::Helper),
    }
}

const ADOPTION: [&str; 8] = [
    "adoption-context",
    "adoption-release",
    "adoption-suppress",
    "adoption-recovery-context",
    "adoption-shutdown",
    "adoption-reconnect",
    "adoption-observe-launch",
    "adoption-readiness",
];

pub fn parse_request(value: &Value) -> Option<Request> {
    let object = value.as_object()?;
    let kind = object.get("kind")?.as_str()?;
    let extra: &[&str] = match kind {
        "heartbeat" | "snapshot" | "subscribe-events" | "fixture-cleanup" => &[],
        "op" => &["op", "params"],
        "desktop-ready" => &[
            "validStateRead",
            "protocol",
            "serviceVersion",
            "proof",
            "adoptionProof",
        ],
        "helper-context" => &["binding"],
        "query-readiness" => &["installationId", "transactionId"],
        "observe-launch" => &["binding", "launchId"],
        "suppress-lifecycle" | "shutdown-service" | "shutdown-desktop" | "release-reservation" => {
            &["binding", "expected"]
        }
        "effect-ack" => &["effectId"],
        "adoption-shutdown" => &["transactionKind", "binding", "expected"],
        "adoption-reconnect" => &["transactionKind", "binding", "plan"],
        "adoption-observe-launch" | "adoption-readiness" => {
            &["transactionKind", "binding", "branch"]
        }
        k if ADOPTION.contains(&k) => &["transactionKind", "binding"],
        _ => return None,
    };
    let mut allowed = vec!["schema", "kind", "sessionId", "sequence"];
    allowed.extend_from_slice(extra);
    if !only_keys(value, &allowed) || object.get("schema")? != &json!(1) {
        return None;
    }
    let session_id = object
        .get("sessionId")?
        .as_str()
        .filter(|s| identifier(s))?
        .to_owned();
    let sequence = object
        .get("sequence")?
        .as_u64()
        .filter(|n| *n > 0 && integer(*n))?;
    let str_field = |key: &str, check: fn(&str) -> bool| {
        object.get(key).and_then(Value::as_str).is_some_and(check)
    };
    let binding = if extra.contains(&"binding") {
        Some(Binding::from_object(object.get("binding")?)?)
    } else {
        None
    };
    if binding.is_some()
        && !only_keys(
            object.get("binding")?,
            &[
                "schema",
                "commandId",
                "installationId",
                "transactionId",
                "revision",
                "nonce",
            ],
        )
    {
        return None;
    }
    let ok = match kind {
        "op" => str_field("op", |s| !s.is_empty()),
        "desktop-ready" => {
            object.get("validStateRead") == Some(&json!(true))
                && object.get("protocol") == Some(&json!(3))
                && object.get("serviceVersion").is_some_and(Value::is_string)
                && object
                    .get("proof")
                    .is_some_and(|p| p.is_null() || p.is_object())
                && object.get("adoptionProof").is_none_or(Value::is_object)
        }
        "query-readiness" => {
            str_field("installationId", identifier) && str_field("transactionId", identifier)
        }
        "observe-launch" => str_field("launchId", hash),
        "suppress-lifecycle" | "shutdown-service" | "shutdown-desktop" | "release-reservation" => {
            object
                .get("expected")
                .is_some_and(|e| e.is_null() || process(e))
        }
        "effect-ack" => str_field("effectId", identifier),
        "adoption-shutdown" => object.get("expected").is_some_and(process),
        "adoption-reconnect" => object.get("plan").is_some_and(Value::is_object),
        "adoption-observe-launch" | "adoption-readiness" => {
            matches!(
                object.get("branch").and_then(Value::as_str),
                Some("managed" | "original")
            )
        }
        _ => true,
    };
    let adoption_ok =
        !ADOPTION.contains(&kind) || object.get("transactionKind") == Some(&json!("adoption"));
    (ok && adoption_ok).then(|| Request {
        kind: kind.to_owned(),
        session_id,
        sequence,
        binding,
        body: object.clone(),
    })
}

pub fn alive(sequence: u64) -> Value {
    json!({"schema":1,"kind":"alive","sequence":sequence})
}

pub fn ack(action: &str, binding: &Binding) -> Value {
    json!({"schema":1,"kind":"ack","action":action,"binding":binding})
}

#[cfg(test)]
#[path = "tests/control.rs"]
mod tests;
