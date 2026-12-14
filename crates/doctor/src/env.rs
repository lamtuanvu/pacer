//! What a check may touch. Everything outside the pacer home goes through these seams, so a
//! test hands in a recording fake and never reaches the real service manager, a real agent CLI
//! or the network.
use pacer_foundation::Ctx;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

/// What a probe command printed.
#[derive(Clone, Debug, Default)]
pub struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// `ctx.which` and `ctx.run` of the TypeScript doctor.
pub trait Probes: Send + Sync {
    fn which(&self, name: &str) -> Option<PathBuf>;
    fn run(&self, argv: &[String], timeout: Duration) -> std::io::Result<Ran>;
}

/// What `service status` found, or why the manager would not say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceFacts {
    pub installed: bool,
    pub running: bool,
    pub healthy: bool,
    pub binary_matches: bool,
}

pub trait ServiceProbe: Send + Sync {
    fn status(&self) -> Result<ServiceFacts, String>;
}

pub struct DoctorEnv {
    pub ctx: Ctx,
    pub exe: PathBuf,
    pub probes: Arc<dyn Probes>,
    pub service: Arc<dyn ServiceProbe>,
}

impl DoctorEnv {
    /// The real probes. The service probe goes through the install gate, which hands a
    /// development build or a temporary home a manager that refuses every call.
    pub fn system(ctx: Ctx) -> Self {
        let exe = std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .unwrap_or_default();
        let path = ctx.env.get("PATH").cloned().unwrap_or_default();
        let service = GateService {
            env: ctx.env.clone(),
            exe: exe.clone(),
        };
        Self {
            ctx,
            exe,
            probes: Arc::new(SystemProbes { path }),
            service: Arc::new(service),
        }
    }
}

pub struct SystemProbes {
    pub path: String,
}

pub fn which_in(name: &str, path: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    path.split(':')
        .filter(|dir| !dir.is_empty())
        .find_map(|dir| {
            let candidate = Path::new(dir).join(name);
            let meta = std::fs::metadata(&candidate).ok()?;
            (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(candidate)
        })
}

impl Probes for SystemProbes {
    fn which(&self, name: &str) -> Option<PathBuf> {
        which_in(name, &self.path)
    }

    fn run(&self, argv: &[String], timeout: Duration) -> std::io::Result<Ran> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| std::io::Error::other("empty command"))?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                let mut ran = Ran {
                    code: status.code(),
                    ..Ran::default()
                };
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_string(&mut ran.stdout);
                }
                if let Some(mut err) = child.stderr.take() {
                    let _ = err.read_to_string(&mut ran.stderr);
                }
                return Ok(ran);
            }
            if Instant::now() >= deadline {
                // Only the child this probe started.
                let _ = child.kill();
                let _ = child.wait();
                return Ok(Ran {
                    timed_out: true,
                    ..Ran::default()
                });
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

struct GateService {
    env: std::collections::HashMap<String, String>,
    exe: PathBuf,
}

impl ServiceProbe for GateService {
    fn status(&self) -> Result<ServiceFacts, String> {
        use pacer_install::service::Setup;
        let setup = Setup::from_env(&self.env, &self.exe)?;
        let status = setup
            .service()
            .status(Duration::from_secs(2))
            .map_err(|failure| failure.message().to_owned())?;
        Ok(ServiceFacts {
            installed: status.installed,
            running: status.running,
            healthy: status.healthy,
            binary_matches: status.binary_matches,
        })
    }
}
