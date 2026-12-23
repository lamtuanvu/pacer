//! The OS notifier (S2.4): `osascript` on macOS, `notify-send` on Linux. It replaces the
//! bundled `pacer-notify` plugin and keeps its exact commands. Title and body travel as
//! separate argv entries and never reach script text, the child gets no stdin and its output
//! is dropped, and a child still running after 5 s is killed. Anything but exit 0 is "not
//! delivered", so the pump retries on a later pass and never fails.
use crate::notifier::{Message, Notifier};
use pacer_foundation::Ctx;
use std::{
    ffi::OsString,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// How long the notification command may run before it is killed.
pub const DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);
const TITLE_MAX: usize = 256;
const BODY_MAX: usize = 2048;

/// Where notifications can be posted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Linux,
    /// Nothing is spawned.
    Other,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

/// The command for one message, or `None` where the platform has none. Title and body are the
/// last arguments; `--` (Linux) or the script lines (macOS) keep them from reading as options.
pub fn argv(platform: Platform, title: &str, body: &str) -> Option<Vec<String>> {
    let title = clean(title, TITLE_MAX);
    let body = clean(body, BODY_MAX);
    match platform {
        Platform::MacOs => {
            // A leading dash would read as an osascript option; a space keeps the text intact.
            let guard = |t: String| {
                if t.starts_with('-') {
                    format!(" {t}")
                } else {
                    t
                }
            };
            let (title, body) = (guard(title), guard(body));
            Some(
                [
                    "osascript",
                    "-e",
                    "on run argv",
                    "-e",
                    "display notification (item 2 of argv) with title (item 1 of argv)",
                    "-e",
                    "end run",
                ]
                .into_iter()
                .map(String::from)
                .chain([title, body])
                .collect(),
            )
        }
        Platform::Linux => Some(vec!["notify-send".into(), "--".into(), title, body]),
        Platform::Other => None,
    }
}

/// Bounds the text (already clipped by the pump; this is the notifier's own guard) and drops
/// NUL, which no argv entry may hold.
fn clean(text: &str, max: usize) -> String {
    let text = text.replace('\0', " ");
    if text.encode_utf16().count() <= max {
        return text;
    }
    format!("{}…", crate::slice_utf16(&text, max - 1))
}

/// Posts a desktop notification through the platform's command.
pub struct OsNotifier {
    platform: Platform,
    /// The directories searched for the command; `None` uses the process `PATH`.
    search_path: Option<OsString>,
    timeout: Duration,
}

impl OsNotifier {
    pub fn new() -> Self {
        Self::with_platform(Platform::current())
    }
    pub fn with_platform(platform: Platform) -> Self {
        Self {
            platform,
            search_path: None,
            timeout: DELIVERY_TIMEOUT,
        }
    }
    /// Looks the command up in `path` (a `PATH`-style list) and runs the child with it.
    pub fn with_search_path(mut self, path: impl Into<OsString>) -> Self {
        self.search_path = Some(path.into());
        self
    }
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn resolve(&self, name: &str) -> Option<PathBuf> {
        let path = self
            .search_path
            .clone()
            .or_else(|| std::env::var_os("PATH"))?;
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| is_executable(candidate))
    }
}

impl Default for OsNotifier {
    fn default() -> Self {
        Self::new()
    }
}

fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

impl Notifier for OsNotifier {
    fn available(&self, _: &Ctx) -> bool {
        match argv(self.platform, "", "") {
            Some(argv) => self.resolve(&argv[0]).is_some(),
            None => false,
        }
    }

    fn deliver(&self, ctx: &Ctx, message: &Message) -> Result<bool, String> {
        // The OS notifier is the bundled `pacer-notify` plugin: with its row off no notifier is
        // found (`findAll(ctx, "notifier")` is empty), nothing is delivered, and the item stays pending.
        // A plugin configuration this process cannot read finds no notifier either ("notifier discovery failed").
        if !matches!(
            pacer_plugin_ops::bundled::state(ctx, "pacer-notify"),
            Ok(Some(state)) if state.is_on()
        ) {
            return Ok(false);
        }
        let Some(argv) = argv(self.platform, &message.title, &message.body) else {
            return Ok(false);
        };
        let Some(program) = self.resolve(&argv[0]) else {
            return Err(format!("{} not found", argv[0]));
        };
        let mut command = Command::new(program);
        command
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // The child sees only what a desktop notification needs, never the service's secrets.
        command.env_clear();
        if let Some(path) = self
            .search_path
            .clone()
            .or_else(|| std::env::var_os("PATH"))
        {
            command.env("PATH", path);
        }
        for (key, value) in std::env::vars_os() {
            let name = key.to_string_lossy();
            let keep = matches!(
                name.as_ref(),
                "HOME"
                    | "LANG"
                    | "DISPLAY"
                    | "WAYLAND_DISPLAY"
                    | "DBUS_SESSION_BUS_ADDRESS"
                    | "XDG_RUNTIME_DIR"
            ) || name.starts_with("LC_");
            if keep {
                command.env(key, value);
            }
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("{} did not start: {e}", argv[0]))?;
        let end = Instant::now() + self.timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status.success()),
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(false);
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{} could not be waited on: {e}", argv[0]));
                }
            }
        }
    }
}
