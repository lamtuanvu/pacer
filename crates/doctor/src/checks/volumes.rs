//! Removable volumes and the code signature that decides whether each update re-prompts.
use crate::{
    env::DoctorEnv,
    model::{Check, Level, remedies},
    registry::DoctorCheck,
};
use std::{path::Path, time::Duration};

pub struct VolumeChecks;

const NAME: &str = "Removable volume access";
const SETTINGS: &str = "Open System Settings > Privacy & Security > Files and Folders and allow Removable Volumes for pacer.";

fn on_volume(path: &str) -> bool {
    path.strip_prefix("/Volumes/")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
}

fn registered_volumes(home: &Path) -> Vec<String> {
    let registry: serde_json::Value = std::fs::read(home.join("state/repos.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let mut paths: Vec<String> = Vec::new();
    for repo in registry.as_object().into_iter().flat_map(|m| m.values()) {
        if let Some(path) = repo["path"].as_str().filter(|p| on_volume(p))
            && !paths.iter().any(|p| p == path)
        {
            paths.push(path.to_owned());
        }
    }
    paths
}

impl DoctorCheck for VolumeChecks {
    fn id(&self) -> &'static str {
        NAME
    }

    fn bound(&self) -> Duration {
        Duration::from_secs(30)
    }

    /// Reads registry state and probes only the registered volume paths; never resolves or
    /// stats a repository in this process. Off macOS there is nothing to check.
    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        if !cfg!(target_os = "macos") {
            return vec![];
        }
        let paths = registered_volumes(&env.ctx.pacer_home);
        let mut checks = Vec::new();
        for path in &paths {
            let argv = ["/bin/ls".to_owned(), "-d".to_owned(), path.clone()];
            checks.push(match env.probes.run(&argv, Duration::from_secs(3)) {
                Ok(ran) if ran.timed_out => Check::warn(NAME, format!("{path}: timed out; permission is probably pending. Look for the macOS permission prompt.")).fix(SETTINGS),
                Ok(ran) if ran.stderr.contains("EPERM") || ran.stderr.contains("Operation not permitted") => {
                    Check::warn(NAME, format!("{path}: access denied ({})", ran.stderr.trim())).fix(SETTINGS)
                }
                Ok(ran) => {
                    let ok = ran.code == Some(0);
                    let detail = if ok {
                        "accessible".to_owned()
                    } else if ran.stderr.trim().is_empty() {
                        format!("probe exited {}", ran.code.map_or("by signal".into(), |c| c.to_string()))
                    } else {
                        ran.stderr.trim().to_owned()
                    };
                    Check::new(NAME, if ok { Level::Ok } else { Level::Warn }, format!("{path}: {detail}"))
                }
                Err(error) => Check::warn(NAME, format!("{path}: {error}")).fix(SETTINGS),
            });
        }
        for check in &mut checks {
            if check.level == Level::Warn {
                check.remedy = Some(remedies::privacy_settings());
            }
        }
        if paths.is_empty() {
            checks.push(Check::info(
                NAME,
                "No registered repositories on removable volumes.",
            ));
            return checks;
        }
        // An ad hoc signature re-prompts for removable volumes on every update; it matters
        // only once a repository lives on one.
        let binary = env
            .probes
            .which("pacer")
            .unwrap_or_else(|| env.exe.clone())
            .display()
            .to_string();
        let argv = ["/usr/bin/codesign".to_owned(), "-dv".to_owned(), binary];
        checks.push(match env.probes.run(&argv, Duration::from_secs(3)) {
            Ok(ran) => {
                let adhoc = format!("{}{}", ran.stdout, ran.stderr).contains("Signature=adhoc");
                let bad = adhoc || ran.code != Some(0) || ran.timed_out;
                let detail = if adhoc {
                    "Installed binary is ad hoc signed; each update can re-prompt for removable volumes until signed with a stable identity.".to_owned()
                } else if ran.timed_out {
                    "Code-signing inspection timed out.".into()
                } else if ran.code != Some(0) {
                    format!("Could not inspect installed binary: {}", ran.stderr.trim())
                } else {
                    "Installed binary is not ad hoc signed.".into()
                };
                let check = Check::new("macOS code signing", if bad { Level::Warn } else { Level::Ok }, detail);
                if adhoc {
                    check.fix("Install a release build signed with a stable identity; downloaded updates use it.")
                } else {
                    check
                }
            }
            Err(error) => Check::warn("macOS code signing", format!("Could not inspect installed binary: {error}")),
        });
        checks
    }
}
