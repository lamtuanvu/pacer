//! Helper pipe messages (`desktop/src-tauri/src/ota/wire.rs`, `helper.rs`; service side
//! `src/update/desktop/adapter.ts`). Every message the service sends is validated with the
//! helper's own rules before it is written; every frame it reads is parsed strictly: unknown
//! keys, missing nullable keys and out-of-grammar values are refused.
use crate::validate::{
    MAX_SAFE_INTEGER, absolute_path, hash, identifier, integer, only_keys, text_len, version,
};
use crate::{Identifiers, ProcessIdentity};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Arch {
    #[serde(rename = "aarch64")]
    Aarch64,
    #[serde(rename = "x86_64")]
    X86_64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ownership {
    Managed,
    Attached,
}

/// Feed channel of a check. Stable is sent by omitting `channel`, so a helper that predates
/// channels still accepts it (`wire.rs` `AdapterCommand::Check`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Nightly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Candidate {
    pub version: String,
    pub arch: Arch,
    pub sha256: String,
    pub signature: String,
    pub url: String,
    pub protocol_majors: Vec<u64>,
    pub rollback_compatible: bool,
    pub notes: String,
}

impl Candidate {
    /// `candidate_valid(value, private = true)`: the bounds the helper applies on the pipe.
    pub fn valid(&self) -> bool {
        version(&self.version)
            && hash(&self.sha256)
            && !self.signature.is_empty()
            && text_len(&self.signature) <= 8192
            && text_len(&self.url) <= 2048
            && self.url.starts_with("https://")
            && url::Url::parse(&self.url).is_ok()
            && !self.protocol_majors.is_empty()
            && self.protocol_majors.len() <= 32
            && self.protocol_majors.iter().all(|n| *n > 0 && integer(*n))
            && text_len(&self.notes) <= 32768
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Installation {
    pub id: String,
    pub app_path: String,
    pub bundle_id: String,
    pub owner_uid: u64,
    pub arch: Arch,
    pub pacer_home: String,
    pub port: u16,
    pub service_label: String,
    pub ownership: Ownership,
    pub version: String,
}

impl Installation {
    pub fn valid(&self, ids: &Identifiers) -> bool {
        identifier(&self.id)
            && self.bundle_id == ids.app
            && integer(self.owner_uid)
            && self.port > 0
            && absolute_path(&self.app_path)
            && absolute_path(&self.pacer_home)
            && !self.service_label.is_empty()
            && text_len(&self.service_label) <= 128
            && version(&self.version)
    }
}

/// The envelope that binds every command and frame to one command id and nonce.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Binding {
    pub schema: u32,
    pub command_id: String,
    pub installation_id: String,
    pub transaction_id: Option<String>,
    pub revision: u64,
    pub nonce: String,
}

const BINDING_KEYS: [&str; 6] = [
    "schema",
    "commandId",
    "installationId",
    "transactionId",
    "revision",
    "nonce",
];

impl Binding {
    /// A fresh binding: a random command id and a 32-byte nonce.
    pub fn fresh(
        installation_id: &str,
        transaction_id: Option<&str>,
        revision: u64,
    ) -> std::io::Result<Self> {
        Ok(Self {
            schema: 1,
            command_id: uuid::Uuid::new_v4().to_string(),
            installation_id: installation_id.to_owned(),
            transaction_id: transaction_id.map(str::to_owned),
            revision,
            nonce: crate::validate::random_nonce()?,
        })
    }

    pub fn valid(&self) -> bool {
        self.schema == 1
            && identifier(&self.command_id)
            && identifier(&self.installation_id)
            && self.transaction_id.as_deref().is_none_or(identifier)
            && integer(self.revision)
            && hash(&self.nonce)
    }

    fn insert_into(&self, object: &mut Map<String, Value>) {
        object.insert("schema".into(), json!(self.schema));
        object.insert("commandId".into(), json!(self.command_id));
        object.insert("installationId".into(), json!(self.installation_id));
        object.insert("transactionId".into(), json!(self.transaction_id));
        object.insert("revision".into(), json!(self.revision));
        object.insert("nonce".into(), json!(self.nonce));
    }

    /// Reads the binding keys of a frame, requiring each (the nullable one included).
    pub fn from_object(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        if BINDING_KEYS.iter().any(|key| !object.contains_key(*key)) {
            return None;
        }
        let picked: Map<String, Value> = BINDING_KEYS
            .iter()
            .filter_map(|key| object.get(*key).map(|v| ((*key).to_owned(), v.clone())))
            .collect();
        let binding: Self = serde_json::from_value(Value::Object(picked)).ok()?;
        binding.valid().then_some(binding)
    }
}

/// What the service asks the helper to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Check {
        channel: Channel,
    },
    Download {
        candidate: Candidate,
    },
    Install {
        candidate: Candidate,
        target: Installation,
    },
    Recover,
    Adopt {
        target: Installation,
    },
    RecoverAdoption,
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Check { .. } => "check",
            Self::Download { .. } => "download",
            Self::Install { .. } => "install",
            Self::Recover => "recover",
            Self::Adopt { .. } => "adopt",
            Self::RecoverAdoption => "recover-adoption",
        }
    }
    /// Install and adopt stop at `prepared` and need the service's authorisation.
    pub fn authorizes(&self) -> bool {
        matches!(self, Self::Install { .. } | Self::Adopt { .. })
    }
    pub fn recovers(&self) -> bool {
        matches!(self, Self::Recover | Self::RecoverAdoption)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterCommand {
    pub binding: Binding,
    pub command: Command,
}

impl AdapterCommand {
    /// `AdapterCommand::validate` of the helper plus `parseAdapterCommand` of the service.
    pub fn valid(&self, ids: &Identifiers) -> bool {
        let binding = &self.binding;
        if !binding.valid() {
            return false;
        }
        let tx = binding.transaction_id.is_some();
        match &self.command {
            Command::Check { .. } => !tx,
            Command::Download { candidate } => !tx && candidate.valid(),
            Command::Recover | Command::RecoverAdoption => tx,
            Command::Adopt { target } => {
                tx && target.ownership == Ownership::Attached
                    && target.id == binding.installation_id
                    && target.valid(ids)
            }
            Command::Install { candidate, target } => {
                tx && candidate.valid()
                    && candidate.rollback_compatible
                    && target.arch == candidate.arch
                    && target.id == binding.installation_id
                    && target.valid(ids)
            }
        }
    }

    pub fn to_value(&self) -> Value {
        let mut object = Map::new();
        self.binding.insert_into(&mut object);
        object.insert("command".into(), json!(self.command.name()));
        match &self.command {
            Command::Check { channel } => {
                if *channel == Channel::Nightly {
                    object.insert("channel".into(), json!("nightly"));
                }
            }
            Command::Download { candidate } => {
                object.insert("candidate".into(), json!(candidate));
            }
            Command::Install { candidate, target } => {
                object.insert("candidate".into(), json!(candidate));
                object.insert("target".into(), json!(target));
            }
            Command::Adopt { target } => {
                object.insert("target".into(), json!(target));
            }
            Command::Recover | Command::RecoverAdoption => {}
        }
        Value::Object(object)
    }
}

/// Parses a command as the helper does (`AdapterCommand::validate_shape` and `validate`).
/// The service only writes commands; this reader is for the parity tests and fake helpers.
pub fn parse_command(value: &Value, ids: &Identifiers) -> Option<AdapterCommand> {
    let object = value.as_object()?;
    let name = object.get("command")?.as_str()?;
    let extra: &[&str] = match name {
        "check" => &["command", "channel"],
        "recover" | "recover-adoption" => &["command"],
        "adopt" => &["command", "target"],
        "download" => &["command", "candidate"],
        "install" => &["command", "candidate", "target"],
        _ => return None,
    };
    let mut allowed: Vec<&str> = BINDING_KEYS.to_vec();
    allowed.extend_from_slice(extra);
    if !only_keys(value, &allowed) {
        return None;
    }
    let binding = Binding::from_object(value)?;
    let command = match name {
        "check" => Command::Check {
            channel: match object.get("channel") {
                None => Channel::Stable,
                Some(channel) => serde_json::from_value(channel.clone()).ok()?,
            },
        },
        "download" => Command::Download {
            candidate: field(object, "candidate")?,
        },
        "install" => Command::Install {
            candidate: field(object, "candidate")?,
            target: field(object, "target")?,
        },
        "recover" => Command::Recover,
        "adopt" => Command::Adopt {
            target: field(object, "target")?,
        },
        _ => Command::RecoverAdoption,
    };
    let command = AdapterCommand { binding, command };
    command.valid(ids).then_some(command)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Committed,
    Restored,
    RecoveryFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteError {
    Network,
    Signature,
    Compatibility,
    Disk,
    Permission,
    Verification,
    Recovery,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameKind {
    Hello {
        version: String,
        bundle_id: String,
        arch: Arch,
    },
    Progress {
        downloaded: u64,
        total: Option<u64>,
    },
    Checked {
        candidate: Option<Candidate>,
    },
    Downloaded {
        candidate: Candidate,
        downloaded: u64,
        total: u64,
    },
    Prepared {
        reservation_id: String,
        journal_sha256: String,
    },
    Authorized {
        reservation_id: String,
        journal_sha256: String,
    },
    Outcome(Outcome),
    Error(RemoteError),
}

impl FrameKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "hello",
            Self::Progress { .. } => "progress",
            Self::Checked { .. } => "checked",
            Self::Downloaded { .. } => "downloaded",
            Self::Prepared { .. } => "prepared",
            Self::Authorized { .. } => "authorized",
            Self::Outcome(_) => "outcome",
            Self::Error(_) => "error",
        }
    }
}

/// A frame the helper sent, already checked against its schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterFrame {
    pub binding: Binding,
    pub sequence: u64,
    pub kind: FrameKind,
}

fn field<T: serde::de::DeserializeOwned>(object: &Map<String, Value>, key: &str) -> Option<T> {
    serde_json::from_value(object.get(key)?.clone()).ok()
}

fn progress_valid(downloaded: u64, total: Option<u64>) -> bool {
    integer(downloaded) && total.is_none_or(|n| integer(n) && downloaded <= n)
}

/// Parses one helper frame: the `frameSchema` of `adapter.ts` and `AdapterFrame::validate`
/// of the helper. Returns `None` for anything else.
pub fn parse_frame(value: &Value, ids: &Identifiers) -> Option<AdapterFrame> {
    let object = value.as_object()?;
    let kind = object.get("kind")?.as_str()?;
    let fields: &[&str] = match kind {
        "hello" => &["version", "bundleId", "arch"],
        "progress" => &["downloadedBytes", "totalBytes"],
        "checked" => &["candidate"],
        "downloaded" => &["candidate", "downloadedBytes", "totalBytes"],
        "prepared" | "authorized" => &["reservationId", "journalSha256"],
        "outcome" => &["outcome"],
        "error" => &["code"],
        _ => return None,
    };
    let mut allowed: Vec<&str> = BINDING_KEYS.to_vec();
    allowed.extend(["kind", "sequence"]);
    allowed.extend_from_slice(fields);
    if !only_keys(value, &allowed) || fields.iter().any(|key| !object.contains_key(*key)) {
        return None;
    }
    let binding = Binding::from_object(value)?;
    let sequence = object
        .get("sequence")?
        .as_u64()
        .filter(|n| *n <= MAX_SAFE_INTEGER)?;
    let kind = match kind {
        "hello" => {
            let version_text: String = field(object, "version")?;
            let bundle_id: String = field(object, "bundleId")?;
            if !version(&version_text) || bundle_id != ids.app {
                return None;
            }
            FrameKind::Hello {
                version: version_text,
                bundle_id,
                arch: field(object, "arch")?,
            }
        }
        "progress" => {
            let downloaded: u64 = field(object, "downloadedBytes")?;
            let total: Option<u64> = field(object, "totalBytes")?;
            if !progress_valid(downloaded, total) {
                return None;
            }
            FrameKind::Progress { downloaded, total }
        }
        "checked" => {
            let candidate: Option<Candidate> = field(object, "candidate")?;
            if candidate.as_ref().is_some_and(|c| !c.valid()) {
                return None;
            }
            FrameKind::Checked { candidate }
        }
        "downloaded" => {
            let candidate: Candidate = field(object, "candidate")?;
            let downloaded: u64 = field(object, "downloadedBytes")?;
            let total: u64 = field(object, "totalBytes")?;
            if !candidate.valid()
                || !progress_valid(downloaded, Some(total))
                || total == 0
                || downloaded != total
            {
                return None;
            }
            FrameKind::Downloaded {
                candidate,
                downloaded,
                total,
            }
        }
        "prepared" | "authorized" => {
            let reservation_id: String = field(object, "reservationId")?;
            let journal_sha256: String = field(object, "journalSha256")?;
            if !identifier(&reservation_id)
                || binding.transaction_id.as_deref() != Some(reservation_id.as_str())
                || !hash(&journal_sha256)
            {
                return None;
            }
            if kind == "prepared" {
                FrameKind::Prepared {
                    reservation_id,
                    journal_sha256,
                }
            } else {
                FrameKind::Authorized {
                    reservation_id,
                    journal_sha256,
                }
            }
        }
        "outcome" => {
            binding.transaction_id.as_ref()?;
            FrameKind::Outcome(field(object, "outcome")?)
        }
        "error" => FrameKind::Error(field(object, "code")?),
        _ => return None,
    };
    Some(AdapterFrame {
        binding,
        sequence,
        kind,
    })
}

/// The service's continuation after `prepared`: `authorize-install`.
pub fn install_authorization(
    binding: &Binding,
    reservation_id: &str,
    journal_sha256: &str,
) -> Option<Value> {
    if !binding.valid()
        || !identifier(reservation_id)
        || binding.transaction_id.as_deref() != Some(reservation_id)
        || !hash(journal_sha256)
    {
        return None;
    }
    let mut object = Map::new();
    binding.insert_into(&mut object);
    object.insert("kind".into(), json!("authorize-install"));
    object.insert("reservationId".into(), json!(reservation_id));
    object.insert("journalSha256".into(), json!(journal_sha256));
    Some(Value::Object(object))
}

/// The first frame on the helper's stdin (`helper.rs` `Bootstrap`): which service started it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Bootstrap {
    pub schema: u32,
    pub kind: String,
    pub home: PathBuf,
    pub port: u16,
    pub service: ProcessIdentity,
    pub executable: PathBuf,
}

fn helper_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    path.is_absolute()
        && bytes.len() <= 4096
        && !bytes.contains(&0)
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
}

impl Bootstrap {
    pub fn new(home: PathBuf, port: u16, service: ProcessIdentity, executable: PathBuf) -> Self {
        Self {
            schema: 1,
            kind: "helper-bootstrap".into(),
            home,
            port,
            service,
            executable,
        }
    }

    /// `Bootstrap::read` of the helper: what it accepts.
    pub fn valid(&self) -> bool {
        self.schema == 1
            && self.kind == "helper-bootstrap"
            && self.port != 0
            && helper_path(&self.home)
            && helper_path(&self.executable)
            && self.service.pid != 0
            && !self.service.boot_id.is_empty()
            && !self.service.birth.is_empty()
    }
}

#[cfg(test)]
#[path = "tests/adapter.rs"]
mod tests;
