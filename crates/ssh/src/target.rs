//! Host aliases, ssh targets, shell quoting and completion nonces.

use crate::error::{Result, invalid};
use std::io::Read;

/// `^[a-z0-9][a-z0-9-]*$`, the configured host alias.
pub fn valid_alias(value: &str) -> bool {
    let b = value.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// `^[A-Za-z0-9._@][A-Za-z0-9._@-]*$`, the value handed to `ssh`. It cannot begin with `-`, so it
/// can never be read as an option (`-oProxyCommand=...`), and it holds no shell character.
pub fn valid_target(value: &str) -> bool {
    let b = value.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_alphanumeric() || b".@_".contains(&b[0]))
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || b"._@-".contains(c))
}

/// Match `shq` in `src/install/fsx.ts`: bare when only `[A-Za-z0-9_/.:=@%+-]`, else single-quoted.
pub fn shq(value: &str) -> String {
    let bare = !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_/.:=@%+-".contains(&c));
    if bare {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// A configured host: its alias and the ssh target it connects to, both checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostTarget {
    alias: String,
    ssh: String,
}

impl HostTarget {
    pub fn new(alias: &str, ssh: &str) -> Result<Self> {
        if !valid_alias(alias) || alias == "local" {
            return invalid("host alias");
        }
        if !valid_target(ssh) {
            return invalid("ssh target");
        }
        Ok(Self {
            alias: alias.to_owned(),
            ssh: ssh.to_owned(),
        })
    }

    pub fn alias(&self) -> &str {
        &self.alias
    }

    pub fn ssh(&self) -> &str {
        &self.ssh
    }
}

/// `^[a-f0-9-]{36}$`.
pub fn valid_nonce(value: &str) -> bool {
    value.len() == 36
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c) || c == b'-')
}

/// A random version-4 UUID: the completion marker no remote text can predict.
pub fn new_nonce() -> String {
    let mut bytes = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if read.is_err() {
        // No entropy source: derive from the clock and pid so two calls still differ.
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mixed = format!("{seed}-{}", std::process::id());
        use sha2::{Digest, Sha256};
        bytes.copy_from_slice(&Sha256::digest(mixed.as_bytes())[..16]);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// Control characters and DEL: `/[\u0000-\u001f\u007f]/`.
pub fn has_control(value: &str) -> bool {
    value.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn targets_cannot_be_options() {
        for bad in [
            "-oProxyCommand=x",
            "",
            "a b",
            "a;b",
            "a\nb",
            "$(x)",
            "a/b",
            "a`b",
        ] {
            assert!(!valid_target(bad), "{bad:?}");
        }
        assert!(valid_target("dev@box.example-1"));
        assert!(valid_alias("box-1") && !valid_alias("Box") && !valid_alias("-x"));
        assert!(HostTarget::new("local", "box").is_err());
    }

    #[test]
    fn quoting_matches_the_typescript_shq() {
        assert_eq!(shq("/a/b-c.d:e=f@g%h+i"), "/a/b-c.d:e=f@g%h+i");
        assert_eq!(shq(""), "''");
        assert_eq!(shq("it's"), "'it'\\''s'");
        assert_eq!(shq("a b"), "'a b'");
    }

    #[test]
    fn nonces_are_uuid_shaped_and_unique() {
        let (a, b) = (new_nonce(), new_nonce());
        assert!(valid_nonce(&a) && a != b);
    }
}
