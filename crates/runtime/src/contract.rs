//! The loop contract (design §3.2): what a background loop tells the scheduler, and what the
//! scheduler hands each tick.
use crate::keepalive::{KeepAlive, KeepAlives};
use std::{borrow::Cow, fmt, path::PathBuf, time::Duration};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// A loop's stable name: the key of its health entry and of its log lines.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LoopName(Cow<'static, str>);

impl LoopName {
    pub const fn new(name: &'static str) -> Self {
        Self(Cow::Borrowed(name))
    }
    pub fn owned(name: String) -> Self {
        Self(Cow::Owned(name))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LoopName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Names a wake-up source. [`crate::Runtime::wake`] with this key makes every loop that
/// listens on it tick at once instead of waiting out its interval.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WakeKey(Cow<'static, str>);

impl WakeKey {
    pub const fn new(key: &'static str) -> Self {
        Self(Cow::Borrowed(key))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// When a loop stops during shutdown. Phases stop in this order, each phase completely (or
/// until the shutdown deadline) before the next: nothing new is launched while work that is
/// already running is still being tracked, and events are published after the last settle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StopPhase {
    /// Loops that start new work (drain).
    Intake,
    /// Loops that track running work (supervise).
    Track,
    /// Loops that publish what happened (pump, notifications).
    Publish,
    /// Everything else (usage, status, sweep, retention, certification).
    Housekeeping,
}

/// How often a loop ticks and how long a tick may take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    /// Delay before the first tick after the loop starts.
    pub first_delay: Duration,
    /// Delay between the end of one healthy tick and the start of the next.
    pub every: Duration,
    /// Up to this much is added to `every`, so loops on one host do not line up.
    pub jitter: Duration,
    /// A tick still running after this long is reported as an overrun. It is not killed: the
    /// next tick waits until it returns.
    pub deadline: Duration,
    /// Optional wake-up source that cuts the wait short.
    pub wake: Option<WakeKey>,
    pub phase: StopPhase,
}

impl Schedule {
    /// Ticks every `every`, starting at once, with a 10 s deadline, stopping with housekeeping.
    pub fn every(every: Duration) -> Self {
        Self {
            first_delay: Duration::ZERO,
            every,
            jitter: Duration::ZERO,
            deadline: Duration::from_secs(10),
            wake: None,
            phase: StopPhase::Housekeeping,
        }
    }
    pub fn first_delay(mut self, delay: Duration) -> Self {
        self.first_delay = delay;
        self
    }
    pub fn jitter(mut self, jitter: Duration) -> Self {
        self.jitter = jitter;
        self
    }
    pub fn deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }
    pub fn wake_on(mut self, key: WakeKey) -> Self {
        self.wake = Some(key);
        self
    }
    pub fn phase(mut self, phase: StopPhase) -> Self {
        self.phase = phase;
        self
    }
}

/// What a tick says about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TickReport {
    /// Tick again at once instead of waiting out the interval (for example a drain that
    /// launched one task and may launch another).
    pub again: bool,
}

impl TickReport {
    pub fn done() -> Self {
        Self::default()
    }
    pub fn again() -> Self {
        Self { again: true }
    }
}

/// A tick that failed. The scheduler records it and retries the loop after a backoff.
#[derive(Debug, thiserror::Error)]
pub enum LoopError {
    #[error("{0}")]
    Failed(String),
}

impl LoopError {
    pub fn msg(message: impl fmt::Display) -> Self {
        Self::Failed(message.to_string())
    }
}

/// A background loop. `tick` is blocking: the scheduler runs it on the blocking pool, never on
/// the request path, and never runs two ticks of one loop at the same time.
pub trait Loop: Send + Sync + 'static {
    fn name(&self) -> LoopName;
    fn schedule(&self) -> Schedule;
    fn tick(&self, cx: &TickCx) -> Result<TickReport, LoopError>;
}

/// What one tick gets from the scheduler.
pub struct TickCx {
    name: LoopName,
    cancel: CancellationToken,
    deadline: Instant,
    keepalives: KeepAlives,
}

impl TickCx {
    pub(crate) fn new(
        name: LoopName,
        cancel: CancellationToken,
        deadline: Instant,
        keepalives: KeepAlives,
    ) -> Self {
        Self {
            name,
            cancel,
            deadline,
            keepalives,
        }
    }

    /// A context outside any scheduler, for one-off runs and loop tests: never cancelled, no
    /// keep-alive timer behind it.
    pub fn detached(name: LoopName, deadline: Duration) -> Self {
        Self::new(
            name,
            CancellationToken::new(),
            Instant::now() + deadline,
            KeepAlives::default(),
        )
    }

    pub fn name(&self) -> &LoopName {
        &self.name
    }
    /// True once shutdown has started: finish the current step and return.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
    pub fn token(&self) -> &CancellationToken {
        &self.cancel
    }
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
    /// Time left before this tick is reported as an overrun.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
    /// Keeps the file lock at `path` fresh for as long as the returned guard lives. The
    /// scheduler's own timer refreshes it, so a long tick cannot let it go stale.
    pub fn keep_alive(&self, path: PathBuf) -> KeepAlive {
        self.keepalives.hold(path)
    }
}
