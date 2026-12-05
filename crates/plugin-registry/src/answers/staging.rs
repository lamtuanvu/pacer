//! Chunked plugin result assembly (flag-off `ResultStaging`).

use pacer_foundation::api::{Code, CoreError};
use regex::Regex;
use serde_json::{Value, json};
use std::{io::Write, path::PathBuf};
use tempfile::TempDir;

const CHUNK_MAX: usize = 262_144;
const RESULT_MAX: usize = 16 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message.into())
}

fn unavailable(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::PluginUnavailable, error.to_string())
}

pub struct ResultStaging {
    path: PathBuf,
    _dir: TempDir,
    bytes: usize,
    finished: bool,
}

impl ResultStaging {
    pub fn new() -> Result<Self, CoreError> {
        let dir = TempDir::new().map_err(unavailable)?;
        let path = dir.path().join("result.json");
        std::fs::write(&path, []).map_err(unavailable)?;
        Ok(Self {
            path,
            _dir: dir,
            bytes: 0,
            finished: false,
        })
    }

    pub fn stage(&mut self, offset: usize, base64: &str) -> Result<Value, CoreError> {
        if self.finished {
            return Err(invalid("result transfer is already complete"));
        }
        if offset != self.bytes {
            return Err(invalid("result chunk offset must be contiguous"));
        }
        if base64.is_empty() || base64.len() > 349_528 {
            return Err(invalid("invalid result chunk encoding"));
        }
        static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        #[allow(clippy::expect_used)]
        let re = RE.get_or_init(|| {
            Regex::new(r"^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$")
                .expect("base64 pattern")
        });
        if !re.is_match(base64) {
            return Err(invalid("invalid result chunk encoding"));
        }
        use base64::Engine;
        let chunk = base64::engine::general_purpose::STANDARD
            .decode(base64)
            .map_err(|_| invalid("invalid result chunk encoding"))?;
        if chunk.is_empty() || chunk.len() > CHUNK_MAX || self.bytes + chunk.len() > RESULT_MAX {
            return Err(invalid("result exceeds 16 MiB limit"));
        }
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .map_err(unavailable)?;
        file.write_all(&chunk).map_err(unavailable)?;
        self.bytes += chunk.len();
        Ok(json!({"bytes": self.bytes}))
    }

    pub fn finish(&mut self, expected_bytes: usize) -> Result<Value, CoreError> {
        self.finished = true;
        if expected_bytes == 0 || expected_bytes != self.bytes {
            return Err(invalid(
                "result completion length does not match staged bytes",
            ));
        }
        let bytes = std::fs::read(&self.path).map_err(unavailable)?;
        if bytes.len() != expected_bytes {
            return Err(invalid(
                "result completion length does not match staged bytes",
            ));
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| invalid("staged result is not complete valid JSON"))?;
        serde_json::from_str(&text).map_err(|_| invalid("staged result is not complete valid JSON"))
    }
}
