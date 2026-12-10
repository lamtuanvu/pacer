//! The login service, the installation owner, the plugin host socket and the background
//! worker's own report.
use crate::{
    env::DoctorEnv,
    model::{Check, Level, remedies},
    registry::DoctorCheck,
};
use pacer_install::{owner, roots::InstallRoots};
use serde_json::Value;
use std::{
    os::unix::{fs::FileTypeExt, net::UnixStream},
    path::Path,
    time::Duration,
};

pub struct ServiceChecks;

impl DoctorCheck for ServiceChecks {
    fn id(&self) -> &'static str {
        "Service"
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        vec![match env.service.status() {
            Err(error) => Check::info("Service", error),
            Ok(s) => {
                let good = s.installed && s.running && s.healthy && s.binary_matches;
                let detail = format!(
                    "installed: {}; running: {}; healthy: {}; binary matches current: {}",
                    s.installed, s.running, s.healthy, s.binary_matches
                );
                if good {
                    Check::ok("Service", detail)
                } else {
                    let reinstall = !s.installed || !s.binary_matches;
                    Check::warn("Service", detail)
                        .fix(if reinstall {
                            "pacer service install"
                        } else {
                            "pacer service restart"
                        })
                        .remedy(remedies::service(if reinstall {
                            "Install service"
                        } else {
                            "Restart service"
                        }))
                }
            }
        }]
    }
}

pub struct HostSocket;

enum Probe {
    Live,
    Stale,
    Gone,
}

fn probe(socket: &Path) -> Probe {
    match UnixStream::connect(socket) {
        Ok(_) => Probe::Live,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Probe::Gone,
        // A full accept backlog leaves the connect pending; only a live listener does that.
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Probe::Live,
        Err(_) => Probe::Stale,
    }
}

impl DoctorCheck for HostSocket {
    fn id(&self) -> &'static str {
        "Plugin host socket"
    }

    fn bound(&self) -> Duration {
        Duration::from_secs(3)
    }

    /// Who holds this home's plugin host socket. No socket, no check.
    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        const NAME: &str = "Plugin host socket";
        let run = env.ctx.pacer_home.join("run");
        let socket = run.join("host.sock");
        let Ok(meta) = std::fs::symlink_metadata(&socket) else {
            return vec![];
        };
        if !meta.file_type().is_socket() {
            return vec![
                Check::warn(NAME, format!("{} is not a socket; pacer serve with the native plugin host refuses to replace it", socket.display()))
                    .fix(format!("remove {}", socket.display())),
            ];
        }
        match probe(&socket) {
            Probe::Gone => vec![],
            Probe::Stale => vec![Check::info(
                NAME,
                format!(
                    "{} is stale; the next pacer serve replaces it",
                    socket.display()
                ),
            )],
            Probe::Live => {
                let pid = std::fs::read_to_string(run.join("host.sock.pid"))
                    .ok()
                    .map(|t| t.trim().to_owned())
                    .filter(|t| {
                        !t.is_empty()
                            && t.len() <= 10
                            && t.chars().all(|c| c.is_ascii_digit())
                            && !t.starts_with('0')
                    })
                    .unwrap_or_else(|| "unknown".into());
                vec![Check::info(
                    NAME,
                    format!(
                        "{} is live (owner pid {pid}); another pacer serve on this home exits 3 until it stops. Stop the owner (pacer service stop) or wait for it to exit.",
                        socket.display()
                    ),
                )]
            }
        }
    }
}

/// Who owns the installation: the CLI or the desktop app. A record that cannot be read is
/// reported; an absent one is a fresh home.
pub struct OwnerCheck;

impl DoctorCheck for OwnerCheck {
    fn id(&self) -> &'static str {
        "Installation owner"
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        let Ok(roots) = InstallRoots::resolve(&env.ctx.env) else {
            return vec![];
        };
        let file = roots.owner_file();
        match (owner::read_owner(&roots), file.exists()) {
            (Some(record), _) => vec![Check::info(
                "Installation owner",
                format!("{} ({})", record.owner.as_str(), record.executable),
            )],
            (None, true) => vec![Check::warn(
                "Installation owner",
                format!("{} cannot be read; updates and the service registration will not know who owns this install", file.display()),
            )
            .fix("pacer service install")
            .remedy(remedies::service("Install service"))],
            (None, false) => vec![],
        }
    }
}

/// The background worker mirrors its health to `state/background-worker.json`.
pub struct BackgroundWorker;

impl DoctorCheck for BackgroundWorker {
    fn id(&self) -> &'static str {
        "Background worker"
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        let path = env.ctx.pacer_home.join("state/background-worker.json");
        let Some(bg) = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        else {
            return vec![];
        };
        let Some(state) = bg["state"].as_str() else {
            return vec![];
        };
        let restarts = bg["restarts"].as_u64().unwrap_or(0);
        let last = bg["lastError"].as_str().unwrap_or("none");
        vec![Check::new(
            "Background worker",
            if state == "running" {
                Level::Ok
            } else {
                Level::Warn
            },
            format!("state: {state}; restarts: {restarts}; last error: {last}"),
        )]
    }
}
