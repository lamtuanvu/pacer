use std::os::unix::process::CommandExt;
use std::{collections::HashMap, path::Path, process::Command};

#[derive(Debug)]
pub enum CoreCommand {
    Argv(Vec<String>),
}

#[derive(Debug, thiserror::Error)]
pub enum CoreMissing {
    #[error("PACER_CORE_ARGV must be a non-empty JSON array of strings")]
    InvalidArgv,
    #[error("pacer-core is missing next to {0}. Reinstall pacer")]
    Missing(String),
    #[error("Reinstall the complete desktop app to restore its bundled core")]
    Bundled,
}

/// Whether this process runs with the TypeScript core (`PACER_CORE`, read once per process).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreMode {
    On,
    Off,
}

#[derive(Debug, thiserror::Error)]
pub enum CoreModeError {
    #[error("PACER_CORE must be `on` or `off`, not `{0}`")]
    Invalid(String),
    #[error("PACER_CORE=on needs a build with the `core` feature")]
    NotBuilt,
}

/// `PACER_CORE=off|on`. Unset means on in a build with the `core` feature and off in one without.
pub fn core_mode(env: &HashMap<String, String>) -> Result<CoreMode, CoreModeError> {
    let built = cfg!(feature = "core");
    match env.get("PACER_CORE").map(String::as_str) {
        None | Some("") => Ok(if built { CoreMode::On } else { CoreMode::Off }),
        Some("off") => Ok(CoreMode::Off),
        Some("on") if built => Ok(CoreMode::On),
        Some("on") => Err(CoreModeError::NotBuilt),
        Some(other) => Err(CoreModeError::Invalid(other.to_owned())),
    }
}

pub fn is_bundled_executable(exe: &Path) -> bool {
    let resolved = exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf());
    let parts: Vec<_> = resolved
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts.windows(4).any(|parts| {
        parts[0].to_ascii_lowercase().ends_with(".app")
            && parts[1].eq_ignore_ascii_case("Contents")
            && (parts[2].eq_ignore_ascii_case("Resources")
                || parts[2].eq_ignore_ascii_case("MacOS"))
    })
}

pub fn resolve_core(env: &HashMap<String, String>, exe: &Path) -> Result<Vec<String>, CoreMissing> {
    if let Some(value) = env.get("PACER_CORE_ARGV") {
        let argv: Vec<String> =
            serde_json::from_str(value).map_err(|_| CoreMissing::InvalidArgv)?;
        return if argv.is_empty() {
            Err(CoreMissing::InvalidArgv)
        } else {
            Ok(argv)
        };
    }
    let core = exe.with_file_name("pacer-core");
    if core.is_file() {
        Ok(vec![core.to_string_lossy().into_owned()])
    } else if is_bundled_executable(exe) {
        Err(CoreMissing::Bundled)
    } else {
        Err(CoreMissing::Missing(exe.display().to_string()))
    }
}

pub fn child_env(env: &HashMap<String, String>, exe: &Path) -> HashMap<String, String> {
    let mut child = env.clone();
    child.remove("BUN_OPTIONS");
    child.remove("NODE_OPTIONS");
    child.remove("PACER_INTERNAL_NATIVE_BOOTSTRAP");
    // Only the door that writes a secrets frame announces one; an inherited
    // announcement would leave Core waiting on a stdin that never carries it.
    child.remove("PACER_CORE_SECRETS");
    child
        .entry("PACER_BIN".into())
        .or_insert_with(|| exe.to_string_lossy().into_owned());
    child.insert(
        "PACER_SESSION_HOST".into(),
        exe.to_string_lossy().into_owned(),
    );
    child
}

pub fn exec_core(core: &[String], args: &[String], env: &HashMap<String, String>) -> ! {
    let error = if let Some((program, prefix)) = core.split_first() {
        Command::new(program)
            .args(prefix)
            .args(args)
            .env_clear()
            .envs(env)
            .exec()
    } else {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty core argv")
    };
    eprintln!("pacer: could not start pacer-core: {error}");
    std::process::exit(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn core_mode_reads_the_switch() {
        let env = |v: &str| HashMap::from([("PACER_CORE".to_owned(), v.to_owned())]);
        assert_eq!(core_mode(&env("off")).ok(), Some(CoreMode::Off));
        assert!(core_mode(&env("maybe")).is_err());
        let unset = core_mode(&HashMap::new()).ok();
        assert_eq!(
            unset,
            Some(if cfg!(feature = "core") {
                CoreMode::On
            } else {
                CoreMode::Off
            })
        );
    }
    #[test]
    fn child_environment_does_not_forward_parent_native_authority_claims() {
        let env = HashMap::from([("PACER_INTERNAL_NATIVE_BOOTSTRAP".into(), "untrusted".into())]);
        let child = child_env(&env, Path::new("/tmp/pacer"));
        assert!(!child.contains_key("PACER_INTERNAL_NATIVE_BOOTSTRAP"));
    }
    #[test]
    fn child_environment_drops_an_inherited_secrets_announcement() {
        let env = HashMap::from([("PACER_CORE_SECRETS".into(), "stdin/1".into())]);
        let child = child_env(&env, Path::new("/tmp/pacer"));
        assert!(!child.contains_key("PACER_CORE_SECRETS"));
    }
    #[test]
    fn child_environment_unconditionally_sets_pacer_session_host() {
        let fresh = child_env(&HashMap::new(), Path::new("/opt/pacer/bin/pacer"));
        assert_eq!(
            fresh.get("PACER_SESSION_HOST").map(String::as_str),
            Some("/opt/pacer/bin/pacer")
        );
        let inherited =
            HashMap::from([("PACER_SESSION_HOST".into(), "/spoofed/other/pacer".into())]);
        let overridden = child_env(&inherited, Path::new("/opt/pacer/bin/pacer"));
        assert_eq!(
            overridden.get("PACER_SESSION_HOST").map(String::as_str),
            Some("/opt/pacer/bin/pacer")
        );
    }
}
