//! Shared launch helpers for every driver.

use std::path::{Path, PathBuf};

/// Find `name` on `path_env` (a `PATH` value) the way `execvp` would, so the
/// wrapper can exec an absolute path (N6). A name with a slash is returned
/// as is when it is absolute.
pub fn resolve_program(name: &str, path_env: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if name.contains('/') {
        let p = Path::new(name);
        return p.is_absolute().then(|| p.to_path_buf());
    }
    path_env
        .split(':')
        .filter(|dir| !dir.is_empty() && Path::new(dir).is_absolute())
        .map(|dir| Path::new(dir).join(name))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// The longest value accepted after a flag.
pub const ARGV_TOKEN_MAX: usize = 512;

/// A value that goes into argv after a flag. Argv reaches exec with no
/// shell, so only what could be misread is refused: an empty value, a
/// leading `-` (another option), control characters (NUL included),
/// whitespace, and more than [`ARGV_TOKEN_MAX`] bytes. Vertex `@` ids and
/// Bedrock ARNs pass.
pub fn is_argv_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= ARGV_TOKEN_MAX
        && !value.starts_with('-')
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_that_could_be_flags_or_carry_spaces_are_refused() {
        assert!(is_argv_token("claude-opus-5-5"));
        assert!(is_argv_token("11111111-1111-4111-8111-111111111111"));
        assert!(is_argv_token("opus[1m]"));
        assert!(!is_argv_token("--dangerously-skip-permissions"));
        assert!(!is_argv_token("a b"));
        assert!(!is_argv_token(""));
        assert!(!is_argv_token(&"a".repeat(ARGV_TOKEN_MAX + 1)));
        assert!(is_argv_token(&"a".repeat(ARGV_TOKEN_MAX)));
        // Vertex and Bedrock model ids, as TypeScript launches them.
        assert!(is_argv_token("claude-opus-4-1@20250805"));
        assert!(is_argv_token(
            "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123"
        ));
        for bad in ["-x", "a\tb", "a\nb", "a\u{0}b", "a\u{a0}b", "a\u{7f}b"] {
            assert!(!is_argv_token(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_relative_path_entry_is_never_searched() {
        assert_eq!(resolve_program("sh", "relative:also/relative"), None);
        assert!(resolve_program("sh", "/bin:/usr/bin").is_some());
        assert_eq!(resolve_program("./sh", "/bin"), None);
    }
}
