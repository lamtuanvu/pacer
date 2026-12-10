//! Reloading the caller's own job. `launchctl bootout` stops every process of the job, so the
//! service cannot boot itself out and back in: it re-executes its own binary as
//! `pacer _service-reload <label> <file> [<previous>]` in its own process group, which waits for
//! the reply to reach the client, boots the job out, loads the new registration, and puts the
//! previous one back when the new one does not stay running.
use super::{Service, lock};
use crate::atomic;
use std::{
    collections::HashMap,
    fs, io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// What the helper is asked to do.
#[derive(Clone, Debug)]
pub struct Reload {
    /// The binary to re-execute (the running one).
    pub exe: PathBuf,
    pub label: String,
    pub file: PathBuf,
    /// A copy of the previous registration, when there was one.
    pub previous: Option<PathBuf>,
    /// Where the helper's output goes.
    pub log: PathBuf,
    pub env: HashMap<String, String>,
}

/// How long the helper waits at each step.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// Before booting out: the caller's reply must reach the client first.
    pub delay: Duration,
    /// Between attempts to load.
    pub gap: Duration,
    /// How long the new job must keep running.
    pub stay: Duration,
}

impl Timing {
    pub fn from_env(env: &HashMap<String, String>) -> Self {
        let standard = Self {
            delay: Duration::from_secs(2),
            gap: Duration::from_secs(1),
            stay: Duration::from_secs(5),
        };
        #[cfg(feature = "test-seams")]
        if let Some(ms) = env.get("PACER_TEST_RELOAD_TIMING_MS") {
            let n: Vec<u64> = ms.split(',').filter_map(|v| v.parse().ok()).collect();
            if let [delay, gap, stay] = n[..] {
                return Self {
                    delay: Duration::from_millis(delay),
                    gap: Duration::from_millis(gap),
                    stay: Duration::from_millis(stay),
                };
            }
        }
        let _ = env;
        standard
    }
}

/// Start the helper detached, in its own process group, with its output appended to the log.
pub fn spawn(request: &Reload) -> io::Result<()> {
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&request.log)?;
    let mut child = Command::new(&request.exe)
        .arg("_service-reload")
        .arg(&request.label)
        .arg(&request.file)
        .arg(request.previous.as_deref().unwrap_or(Path::new("")))
        .env_clear()
        .envs(&request.env)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()?;
    // Reap it when it ends, so a long-lived service does not keep a zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

impl Service<'_> {
    fn load(&self, file: &Path, timing: Timing) -> bool {
        for attempt in 0..5 {
            if self.manager.bootstrap(self.label(), file).is_ok() {
                return true;
            }
            if attempt < 4 {
                std::thread::sleep(timing.gap);
            }
        }
        false
    }

    fn stays_running(&self, timing: Timing) -> bool {
        let end = Instant::now() + timing.stay;
        std::thread::sleep(timing.stay);
        Instant::now() >= end
            && self
                .manager
                .state(self.label())
                .is_ok_and(|s| s.loaded && s.running)
    }

    /// `pacer _service-reload <label> <file> [<previous>]`. Returns the exit code.
    pub fn run_reload(&self, args: &[String], timing: Timing) -> i32 {
        let (Some(label), Some(file)) = (args.first(), args.get(1)) else {
            eprintln!("usage: pacer _service-reload <label> <file> [<previous>]");
            return 2;
        };
        let previous = args.get(2).filter(|p| !p.is_empty()).map(PathBuf::from);
        // Only this installation's own registration, and a copy from its own backup directory.
        let backups = self.roots.pacer_home.join("backups/service");
        let valid = label == self.label()
            && Path::new(file) == self.file()
            && previous.as_ref().is_none_or(|p| {
                p.parent() == Some(backups.as_path())
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(&format!("{}.reload-", self.label())))
            });
        if !valid {
            eprintln!("pacer _service-reload: not this installation's registration");
            return 2;
        }
        let file = PathBuf::from(file);
        let finish = |code: i32| {
            if let Some(previous) = &previous {
                let _ = fs::remove_file(previous);
            }
            code
        };
        std::thread::sleep(timing.delay);
        // One install or reload at a time, whoever started it.
        let Ok(_lock) = lock::acquire_for(self.guard, self.roots, Duration::from_secs(60)) else {
            println!("pacer service reload: another service install is running; nothing changed");
            return finish(1);
        };
        let _ = self.manager.bootout(self.label());
        if self.load(&file, timing) && self.stays_running(timing) {
            return finish(0);
        }
        println!(
            "pacer service reload: the new registration in {} did not stay running",
            file.display()
        );
        if let Some(copy) = &previous {
            let _ = self.manager.bootout(self.label());
            // Put back as this build's copy of it: a file TypeScript wrote would not load.
            let restored = fs::read_to_string(copy)
                .ok()
                .and_then(|old| self.reregistered(&old).ok())
                .is_some_and(|text| {
                    atomic::write_atomic(self.guard, &file, text.as_bytes(), 0o644).is_ok()
                })
                && self.load(&file, timing);
            if restored {
                println!("pacer service reload: restored the previous registration");
            } else {
                println!("pacer service reload: could not restore the previous registration");
            }
        }
        finish(1)
    }
}
