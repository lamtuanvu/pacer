//! The one Keychain door for endpoint keys, behind a trait so tests never
//! reach a real Keychain.
//!
//! [`SecurityKeychain`] runs the macOS `security` tool found on the `PATH` of
//! the context's environment. It never falls back to an absolute path: a test
//! whose `PATH` lacks a `security` stub gets "unavailable", not the login
//! Keychain. Values go in through stdin (`security -i`, hex), never argv.

use crate::error::{EndpointError, Result};
use crate::secret::Secret;
use pacer_foundation::Ctx;
#[cfg(any(test, feature = "test-seams"))]
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The Keychain service every pacer endpoint key uses (SEC-2).
pub const SERVICE: &str = "pacer";
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_OUTPUT: u64 = 1 << 20;

/// Generic-password items. Absent is `Ok(None)` / `Ok(false)`, never an error.
pub trait Keychain: Send + Sync {
    /// The value as the store prints it (hex when not printable), or `None`.
    fn read(&self, service: &str, account: &str) -> Result<Option<Secret>>;
    /// Whether the item exists, without reading its value.
    fn exists(&self, service: &str, account: &str) -> Result<bool>;
    /// Add or update, and confirm the item exists afterwards.
    fn write(&self, service: &str, account: &str, value: &[u8]) -> Result<()>;
    /// Delete; a missing item is success.
    fn delete(&self, service: &str, account: &str) -> Result<()>;
}

fn token_ok(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
}

/// The real tool, resolved on the `PATH` of one context.
pub struct SecurityKeychain {
    program: Option<PathBuf>,
    env: Vec<(String, String)>,
}

/// The only `security` production runs (design spec 4.6).
pub const SYSTEM_SECURITY: &str = "/usr/bin/security";

impl SecurityKeychain {
    /// The system tool, always. Whatever the context's `PATH` holds is ignored.
    pub fn system(ctx: &Ctx) -> Self {
        Self::with_program(Some(PathBuf::from(SYSTEM_SECURITY)), ctx)
    }

    /// Production: [`SecurityKeychain::system`]. Under tests and `test-seams`
    /// the tool is looked up on `ctx.env["PATH"]` only, skipping the system
    /// directories, so a context without a stub gets "unavailable" and never
    /// the login Keychain.
    pub fn from_ctx(ctx: &Ctx) -> Self {
        #[cfg(any(test, feature = "test-seams"))]
        {
            let program = ctx
                .env
                .get("PATH")
                .and_then(|path| find_on_path(path, "security"));
            Self::with_program(program, ctx)
        }
        #[cfg(not(any(test, feature = "test-seams")))]
        {
            Self::system(ctx)
        }
    }

    /// The tool this store runs, if any.
    pub fn program(&self) -> Option<&Path> {
        self.program.as_deref()
    }

    fn with_program(program: Option<PathBuf>, ctx: &Ctx) -> Self {
        let env = ["PATH", "HOME", "USER", "LOGNAME", "TMPDIR"]
            .iter()
            .filter_map(|k| ctx.env.get(*k).map(|v| ((*k).to_owned(), v.clone())))
            .collect();
        Self { program, env }
    }

    fn run(&self, args: &[&str], stdin: Option<&str>) -> Result<(i32, Vec<u8>)> {
        let program = self
            .program
            .as_ref()
            .ok_or(EndpointError::KeychainUnavailable)?;
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().map_err(|_| EndpointError::Keychain)?;
        // The deadline covers the stdin write too: a child that never reads
        // cannot hold us past it (the writer thread ends when the child dies).
        let deadline = Instant::now() + TIMEOUT;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            let input = input.to_owned();
            std::thread::spawn(move || {
                // An early exit closes the pipe; the exit code tells the story.
                let _ = pipe.write_all(input.as_bytes());
            });
        }
        let (tx, rx) = mpsc::channel();
        if let Some(out) = child.stdout.take() {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = out.take(MAX_OUTPUT).read_to_end(&mut buf);
                let _ = tx.send(buf);
            });
        }
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code().unwrap_or(-1),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(EndpointError::Keychain);
                }
            }
        };
        let stdout = rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
        Ok((code, stdout))
    }

    fn check_tokens(service: &str, account: &str) -> Result<()> {
        if token_ok(service) && token_ok(account) {
            Ok(())
        } else {
            Err(EndpointError::Keychain)
        }
    }
}

#[cfg(any(test, feature = "test-seams"))]
fn find_on_path(path: &str, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    const SYSTEM: [&str; 5] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin", "/System"];
    path.split(':')
        .filter(|dir| !dir.is_empty() && Path::new(dir).is_absolute())
        .filter(|dir| !SYSTEM.iter().any(|s| Path::new(dir).starts_with(s)))
        .map(|dir| Path::new(dir).join(name))
        .find(|candidate| {
            candidate
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

impl Keychain for SecurityKeychain {
    fn read(&self, service: &str, account: &str) -> Result<Option<Secret>> {
        Self::check_tokens(service, account)?;
        let (code, stdout) = self.run(
            &["find-generic-password", "-s", service, "-a", account, "-w"],
            None,
        )?;
        match code {
            44 => Ok(None),
            0 => {
                let text = String::from_utf8_lossy(&stdout);
                let text = text
                    .strip_suffix("\r\n")
                    .or_else(|| text.strip_suffix('\n'))
                    .unwrap_or(&text);
                Ok((!text.is_empty()).then(|| Secret::new(text)))
            }
            _ => Err(EndpointError::Keychain),
        }
    }

    fn exists(&self, service: &str, account: &str) -> Result<bool> {
        Self::check_tokens(service, account)?;
        let (code, _) = self.run(
            &["find-generic-password", "-s", service, "-a", account],
            None,
        )?;
        match code {
            44 => Ok(false),
            0 => Ok(true),
            _ => Err(EndpointError::Keychain),
        }
    }

    fn write(&self, service: &str, account: &str, value: &[u8]) -> Result<()> {
        Self::check_tokens(service, account)?;
        // Hex on stdin keeps even reversible key data out of argv.
        let line = format!(
            "add-generic-password -U -s {service} -a {account} -X {}\n",
            hex::encode(value)
        );
        let (code, _) = self.run(&["-i"], Some(&line))?;
        if code != 0 {
            return Err(EndpointError::Keychain);
        }
        // Interactive mode can exit 0 after a failed command, and an update can
        // fail while the old item stays: read back and compare to what the tool
        // prints for this value (hex when it is not printable ASCII).
        let printed = if value.iter().all(|b| (0x20..0x7f).contains(b)) {
            String::from_utf8_lossy(value).into_owned()
        } else {
            hex::encode(value)
        };
        match self.read(service, account)? {
            Some(back) if back.expose() == printed => Ok(()),
            _ => Err(EndpointError::Keychain),
        }
    }

    fn delete(&self, service: &str, account: &str) -> Result<()> {
        Self::check_tokens(service, account)?;
        let (code, _) = self.run(
            &["delete-generic-password", "-s", service, "-a", account],
            None,
        )?;
        if code == 0 || code == 44 {
            Ok(())
        } else {
            Err(EndpointError::Keychain)
        }
    }
}

/// An in-memory Keychain for tests. Values are stored as given; `read` returns
/// them as the real tool prints printable values.
#[cfg(any(test, feature = "test-seams"))]
#[derive(Default)]
pub struct MemoryKeychain {
    items: std::sync::Mutex<HashMap<(String, String), Vec<u8>>>,
    pub fail: std::sync::atomic::AtomicBool,
}

#[cfg(any(test, feature = "test-seams"))]
impl MemoryKeychain {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), Vec<u8>>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn check(&self) -> Result<()> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            Err(EndpointError::Keychain)
        } else {
            Ok(())
        }
    }
}

#[cfg(any(test, feature = "test-seams"))]
impl Keychain for MemoryKeychain {
    fn read(&self, service: &str, account: &str) -> Result<Option<Secret>> {
        self.check()?;
        Ok(self
            .lock()
            .get(&(service.to_owned(), account.to_owned()))
            .map(|v| Secret::new(String::from_utf8_lossy(v).into_owned())))
    }
    fn exists(&self, service: &str, account: &str) -> Result<bool> {
        self.check()?;
        Ok(self
            .lock()
            .contains_key(&(service.to_owned(), account.to_owned())))
    }
    fn write(&self, service: &str, account: &str, value: &[u8]) -> Result<()> {
        self.check()?;
        self.lock()
            .insert((service.to_owned(), account.to_owned()), value.to_vec());
        Ok(())
    }
    fn delete(&self, service: &str, account: &str) -> Result<()> {
        self.check()?;
        self.lock()
            .remove(&(service.to_owned(), account.to_owned()));
        Ok(())
    }
}
