//! Endpoint names and key sources (`src/endpoints/keys.ts` `validate`).

use crate::error::{EndpointError, Result};

/// Where an endpoint's key lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    Keychain,
    File,
    None,
    Env(String),
}

impl KeySource {
    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "keychain" => Ok(Self::Keychain),
            "file" => Ok(Self::File),
            "none" => Ok(Self::None),
            _ => {
                let var = text
                    .strip_prefix("env:")
                    .ok_or(EndpointError::InvalidSource)?;
                let mut bytes = var.bytes();
                let first_ok = bytes
                    .next()
                    .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
                if first_ok && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    Ok(Self::Env(var.to_owned()))
                } else {
                    Err(EndpointError::InvalidSource)
                }
            }
        }
    }
}

/// `^[a-z0-9][a-z0-9-]*$`.
pub fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn check_name(name: &str) -> Result<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(EndpointError::InvalidName)
    }
}

/// The environment name the agent receives the key under (`PACER_KEY_<NAME>`).
pub fn key_env_name(name: &str) -> String {
    format!("PACER_KEY_{}", name.to_uppercase().replace('-', "_"))
}
