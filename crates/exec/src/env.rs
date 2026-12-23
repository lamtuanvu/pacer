//! The executor's environment (SEC-2, SEC-7).
//!
//! Service environment, composed with the login environment, minus everything
//! that must never reach an agent: pacer's own credentials and coordinates,
//! the planner's session variables and Core's secrets. Then the account
//! folders, `PACER_ROLE=executor` and `PACER_TASK_ID`. `environment.json`
//! records names and sources only, never values.

use crate::login_env::{Env, TerminalEnv};
use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// Names that are removed outright.
const DENY: [&str; 13] = [
    "PACER_AUTH_TOKEN",
    "PACER_HOST_SOCKET",
    "PACER_HOST_SOCKET_KEY",
    "PACER_RUN_GRANT",
    "PACER_ENFORCEMENT_TOKEN",
    "PACER_WORK_GRANT",
    "PACER_ASSISTANT_GRANT",
    "PACER_REPORT_TOKEN",
    "PACER_RUN_DIR",
    "PACER_TRANSCRIPT_REPORT",
    "PACER_COMPLETION_NONCE",
    "PACER_NATIVE_CONFIG_SYNC_KEY",
    "PACER_CORE_SECRETS",
];
/// Name prefixes that are removed. `PACER_TEST_` stays in `test-seams` builds. `PACER_KEY_` names
/// an endpoint account's key: the service may hold any account's, and an agent gets its own only,
/// from its launch (SEC-2; TypeScript passed them all on).
const DENY_PREFIX: [&str; 4] = [
    "PACER_ADMISSION_",
    "PACER_INTERNAL_",
    "PACER_KEY_",
    "PACER_TEST_",
];

/// The planner session's own variables. An executor that inherits them is
/// treated as part of the planner's session. Configuration such as
/// `CLAUDE_CODE_USE_BEDROCK` is not a session variable and stays.
fn planner_session() -> Regex {
    #[allow(clippy::expect_used)]
    Regex::new(
        r"^(CLAUDECODE|CLAUDE_PID|CLAUDE_CODE_ENTRYPOINT|CLAUDE_CODE_EXECPATH|CLAUDE_CODE_\w*(SESSION|MESSAGING)\w*|CODEX_THREAD_ID|CODEX_SANDBOX\w*|PACER_PLANNER_SESSION)$",
    )
    .expect("a constant pattern")
}

fn denied(name: &str) -> bool {
    DENY.contains(&name)
        || DENY_PREFIX
            .iter()
            .any(|p| name.starts_with(p) && !(cfg!(feature = "test-seams") && *p == "PACER_TEST_"))
}

/// Whether an agent must never receive this variable: the denylist and the
/// planner's session variables.
#[must_use]
pub fn withheld(name: &str) -> bool {
    denied(name) || planner_session().is_match(name)
}

/// `env` without pacer's credentials and the endpoint accounts' keys.
#[must_use]
pub fn without_credentials(env: &HashMap<String, String>) -> HashMap<String, String> {
    env.iter()
        .filter(|(name, _)| !denied(name))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// What a CLI's version, sign-in or status probe gets: the environment it would have without
/// pacer. Its own login stays (a home, a variable such as `CURSOR_API_KEY`); pacer's credentials,
/// the endpoint accounts' keys and the planner's session variables do not.
#[must_use]
pub fn for_probe(env: &HashMap<String, String>) -> HashMap<String, String> {
    let session = planner_session();
    let mut env = without_credentials(env);
    env.retain(|name, _| !session.is_match(name));
    env
}

/// The service environment with everything an agent must never see removed,
/// and nothing added. For a short-lived CLI call that is not an attempt (a
/// model listing, a test task).
#[must_use]
pub fn denylisted(service: &Env) -> Env {
    let session = planner_session();
    service
        .iter()
        .filter(|(name, _)| !denied(name) && !session.is_match(name))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[derive(Debug, Serialize, PartialEq)]
pub struct EnvRecord {
    /// `login-shell` or `service`.
    pub source: String,
    pub reason: Option<String>,
    /// Names the agent receives (sorted); never values.
    pub names: BTreeSet<String>,
    /// Names removed from the base environment.
    pub removed: BTreeSet<String>,
    /// Names set from the account.
    pub account: BTreeSet<String>,
    pub profile_keys: Vec<String>,
}

pub struct Built {
    pub env: Env,
    pub record: EnvRecord,
    /// The login shell's umask for the agent, if it printed a valid one.
    pub umask: Option<String>,
}

/// Names an executor never inherits from the service or planner env: the
/// service's own account folders (unless the user's profile set them, as a
/// terminal would), an in-process `PACER_API`, and the planner's task and work
/// grant. One list, shared by `executor_env` and the endpoint test child.
/// Returns the names removed.
pub fn strip_inherited(env: &mut Env, profile_keys: &[String]) -> BTreeSet<String> {
    let mut removed = BTreeSet::new();
    for key in ["CLAUDE_CONFIG_DIR", "CODEX_HOME"] {
        if !profile_keys.iter().any(|k| k == key) && env.remove(key).is_some() {
            removed.insert(key.to_string());
        }
    }
    if env.get("PACER_API").is_some_and(|v| v == "inprocess") {
        env.remove("PACER_API");
        removed.insert("PACER_API".into());
    }
    for key in ["PACER_TASK_ID", "PACER_WORK_GRANT"] {
        if env.remove(key).is_some() {
            removed.insert(key.to_string());
        }
    }
    removed
}

/// Build the agent's environment. `account` is the account home variables
/// (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, endpoint settings), applied last but
/// before the role. Keys (`PACER_KEY_*`) are not here: they travel on fd 3.
pub fn executor_env(
    base: &TerminalEnv,
    service: &Env,
    account: &Env,
    task_id: &str,
    cwd: &Path,
) -> Built {
    let (mut env, source, reason, profile_keys, umask) = match base {
        TerminalEnv::Login {
            env,
            profile_keys,
            umask,
            ..
        } => (
            env.clone(),
            "login-shell",
            None,
            profile_keys.clone(),
            umask.clone().ok(),
        ),
        TerminalEnv::Service { reason } => (
            service.clone(),
            "service",
            Some(reason.clone()),
            vec![],
            None,
        ),
    };
    let session = planner_session();
    let mut removed = BTreeSet::new();
    env.retain(|name, _| {
        let drop = denied(name) || session.is_match(name);
        if drop {
            removed.insert(name.clone());
        }
        !drop
    });
    removed.extend(strip_inherited(&mut env, &profile_keys));
    env.extend(account.iter().map(|(k, v)| (k.clone(), v.clone())));
    env.insert("PACER_ROLE".into(), "executor".into());
    env.insert("PACER_TASK_ID".into(), task_id.into());
    env.insert("PWD".into(), cwd.display().to_string());
    Built {
        record: EnvRecord {
            source: source.into(),
            reason,
            names: env.keys().cloned().collect(),
            removed,
            account: account.keys().cloned().collect(),
            profile_keys,
        },
        env,
        umask,
    }
}

/// Write `environment.json` (0600): names and sources only, never values.
pub fn write_record(dir: &Path, record: &EnvRecord) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    pacer_foundation::fsutil::write_private(&dir.join("environment.json"), &bytes)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn the_denylist_and_planner_session_variables_never_reach_the_agent() {
        let service = env(&[
            ("PATH", "/usr/bin"),
            ("PACER_AUTH_TOKEN", "t"),
            ("PACER_HOST_SOCKET", "s"),
            ("PACER_RUN_GRANT", "g"),
            ("PACER_REPORT_TOKEN", "r"),
            ("PACER_RUN_DIR", "d"),
            ("PACER_TRANSCRIPT_REPORT", "x"),
            ("PACER_ADMISSION_SESSION", "a"),
            ("PACER_INTERNAL_TOKEN", "i"),
            ("PACER_TEST_FOO", "t"),
            ("PACER_HOST_SOCKET_KEY", "k"),
            ("PACER_KEY_OTHER", "sk-other"),
            ("PACER_ROLE", "orchestrator"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_SESSION_ID", "s"),
            ("CODEX_THREAD_ID", "t"),
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ("CLAUDE_CONFIG_DIR", "/planner"),
        ]);
        let base = TerminalEnv::Service { reason: "x".into() };
        let built = executor_env(
            &base,
            &service,
            &env(&[("CODEX_HOME", "/acct")]),
            "t1",
            Path::new("/w"),
        );
        for gone in [
            "PACER_AUTH_TOKEN",
            "PACER_HOST_SOCKET",
            "PACER_RUN_GRANT",
            "PACER_ENFORCEMENT_TOKEN",
            "PACER_REPORT_TOKEN",
            "PACER_RUN_DIR",
            "PACER_TRANSCRIPT_REPORT",
            "PACER_ADMISSION_SESSION",
            "PACER_INTERNAL_TOKEN",
            "PACER_HOST_SOCKET_KEY",
            "PACER_KEY_OTHER",
            "CLAUDECODE",
            "CLAUDE_CODE_SESSION_ID",
            "CODEX_THREAD_ID",
            "CLAUDE_CONFIG_DIR",
        ] {
            assert!(!built.env.contains_key(gone), "{gone} leaked");
        }
        assert_eq!(built.env["PACER_ROLE"], "executor");
        assert_eq!(built.env["PACER_TASK_ID"], "t1");
        assert_eq!(built.env["CODEX_HOME"], "/acct");
        assert_eq!(built.env["CLAUDE_CODE_USE_BEDROCK"], "1");
        assert_eq!(built.env["PATH"], "/usr/bin");
        // PACER_TEST_* survives only with test-seams.
        assert_eq!(
            built.env.contains_key("PACER_TEST_FOO"),
            cfg!(feature = "test-seams")
        );
        // The record has names, never values.
        let json = serde_json::to_string(&built.record).unwrap();
        assert!(!json.contains("/planner") && !json.contains("\"t\""));
    }

    #[test]
    fn the_accounts_own_key_arrives_and_a_profiles_other_keys_do_not() {
        let base = TerminalEnv::Login {
            env: env(&[("PACER_KEY_OTHER", "sk-other"), ("PACER_KEY_EP", "sk-old")]),
            shell: "/bin/sh".into(),
            umask: Err("x".into()),
            profile_keys: vec![],
        };
        let own = env(&[("PACER_KEY_EP", "sk-own")]);
        let built = executor_env(&base, &Env::new(), &own, "t1", Path::new("/w"));
        assert_eq!(built.env["PACER_KEY_EP"], "sk-own");
        assert!(!built.env.contains_key("PACER_KEY_OTHER"));
        assert!(!built.record.names.contains("PACER_KEY_OTHER"));
        assert!(built.record.removed.contains("PACER_KEY_OTHER"));
        assert!(withheld("PACER_KEY_OTHER"));
    }

    #[test]
    fn a_profile_set_account_folder_stays() {
        let base = TerminalEnv::Login {
            env: env(&[("CODEX_HOME", "/profile"), ("PATH", "/p")]),
            shell: "/bin/sh".into(),
            umask: Ok("0027".into()),
            profile_keys: vec!["CODEX_HOME".into()],
        };
        let built = executor_env(&base, &Env::new(), &Env::new(), "t", Path::new("/w"));
        assert_eq!(built.env["CODEX_HOME"], "/profile");
        assert_eq!(built.umask.as_deref(), Some("0027"));
    }
}
