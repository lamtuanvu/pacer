//! Field grammar shared by the pipe and socket messages (`ota/wire.rs`, `adapter.ts`).
use serde_json::Value;

pub(crate) const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// `^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$`.
pub(crate) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Lowercase hex SHA-256.
pub(crate) fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn integer(value: u64) -> bool {
    value <= MAX_SAFE_INTEGER
}

/// Length in UTF-16 units, as JavaScript and the helper count text.
pub(crate) fn text_len(value: &str) -> usize {
    value.encode_utf16().count()
}

pub(crate) fn absolute_path(value: &str) -> bool {
    value.starts_with('/') && !value.contains('\0') && text_len(value) <= 4096
}

/// The service's `isVersion` grammar, as the helper's `version`.
pub(crate) fn version(value: &str) -> bool {
    let identifiers = |s: &str| {
        !s.is_empty()
            && s.split('.').all(|part| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    };
    let (base, build) = value
        .split_once('+')
        .map_or((value, None), |(a, b)| (a, Some(b)));
    if build.is_some_and(|s| !identifiers(s)) {
        return false;
    }
    let (core, pre) = base
        .split_once('-')
        .map_or((base, None), |(a, b)| (a, Some(b)));
    if pre.is_some_and(|s| !identifiers(s)) {
        return false;
    }
    let parts: Vec<_> = core.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|s| {
            !s.is_empty()
                && s.bytes().all(|b| b.is_ascii_digit())
                && (s.len() == 1 || !s.starts_with('0'))
        })
}

/// Every key of `value` (an object) is in `allowed`.
pub(crate) fn only_keys(value: &Value, allowed: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
}

/// A fresh 32-byte random nonce as lowercase hex.
pub(crate) fn random_nonce() -> std::io::Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| std::io::Error::other("random source unavailable"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grammar_matches_the_helper() {
        assert!(identifier("a-b_c9"));
        assert!(!identifier("-a"));
        assert!(!identifier(&"a".repeat(129)));
        assert!(!identifier("a/b"));
        assert!(hash(&"a".repeat(64)));
        assert!(!hash(&"A".repeat(64)));
        assert!(version("1.2.3"));
        assert!(version("1.2.3-nightly.20261211+abc"));
        assert!(!version("01.2.3"));
        assert!(!version("1.2"));
        assert!(absolute_path("/x"));
        assert!(!absolute_path("x"));
        assert!(!absolute_path("/x\0"));
        let nonce = random_nonce().unwrap_or_default();
        assert!(hash(&nonce));
    }
}
