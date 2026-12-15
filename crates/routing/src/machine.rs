//! The machine guard (R20, `src/engine/machine.ts`): whether a new local task may start now.
//!
//! The guard gates starts only. A missing signal leaves it open. Memory pressure is checked
//! first, then load per core. Samples are shared for [`MACHINE_SAMPLE_MS`].
use serde_json::{Value, json};
use std::{
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

/// `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning, 4 critical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressure {
    Normal,
    Warning,
    Critical,
}

impl Pressure {
    pub fn from_level(level: i64) -> Option<Self> {
        match level {
            1 => Some(Self::Normal),
            2 => Some(Self::Warning),
            4 => Some(Self::Critical),
            _ => None,
        }
    }
    fn rank(self) -> u8 {
        self as u8
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

/// Raw signal sources; tests and acceptance seams replace them.
pub trait MachineReaders: Send + Sync {
    /// The raw pressure level, or `None` where the signal is unavailable.
    fn pressure(&self) -> Option<i64>;
    /// The 1-minute load average and the CPU count.
    fn load(&self) -> Option<(f64, usize)>;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Signals {
    pub memory_pressure: Option<Pressure>,
    pub load_per_core: Option<f64>,
}

/// Scheduling decisions within this window share one sample instead of spawning `sysctl` each time.
pub const MACHINE_SAMPLE_MS: u128 = 5000;

/// The host's own sources: `sysctl` on macOS (2 s limit), the load average elsewhere.
pub struct SystemReaders;

fn sysctl(name: &str) -> Option<String> {
    let mut child = Command::new("/usr/sbin/sysctl")
        .args(["-n", name])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let mut out = String::new();
                std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
                return Some(out);
            }
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if started.elapsed() > Duration::from_secs(2) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

impl MachineReaders for SystemReaders {
    fn pressure(&self) -> Option<i64> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        sysctl("kern.memorystatus_vm_pressure_level")?
            .trim()
            .parse()
            .ok()
    }
    fn load(&self) -> Option<(f64, usize)> {
        let cores = std::thread::available_parallelism().ok()?.get();
        let avg1 = if cfg!(target_os = "macos") {
            // `{ 1.23 4.56 7.89 }`
            let out = sysctl("vm.loadavg")?;
            out.trim_matches(|c: char| c == '{' || c == '}' || c.is_whitespace())
                .split_whitespace()
                .next()?
                .parse()
                .ok()?
        } else {
            std::fs::read_to_string("/proc/loadavg")
                .ok()?
                .split_whitespace()
                .next()?
                .parse()
                .ok()?
        };
        Some((avg1, cores))
    }
}

/// One sample of both signals, rounded to hundredths like `machineSignals`.
pub fn sample(readers: &dyn MachineReaders) -> Signals {
    let load_per_core = readers
        .load()
        .filter(|(avg, cores)| *cores > 0 && avg.is_finite())
        .map(|(avg, cores)| (avg / cores as f64 * 100.0).round() / 100.0);
    Signals {
        memory_pressure: readers.pressure().and_then(Pressure::from_level),
        load_per_core,
    }
}

static CACHE: Mutex<Option<(Instant, Signals)>> = Mutex::new(None);

/// The shared system sample; reuses one taken within [`MACHINE_SAMPLE_MS`].
pub fn system_signals() -> Signals {
    // The lock is not held while sampling: a slow `sysctl` must not stall other readers.
    if let Ok(cache) = CACHE.lock()
        && let Some((at, signals)) = *cache
        && at.elapsed().as_millis() < MACHINE_SAMPLE_MS
    {
        return signals;
    }
    let signals = sample(&SystemReaders);
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some((Instant::now(), signals));
    }
    signals
}

/// `execution.local_memory_pressure_limit` and `execution.local_load_limit`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// `off`, or the lowest pressure that holds starts.
    pub pressure: Option<Pressure>,
    pub load: Option<f64>,
}

impl Limits {
    /// From a strategy's `execution` section (snake_case keys, defaults `critical` and none).
    pub fn from_strategy(strategy: &Value) -> Self {
        let exec = &strategy["execution"];
        let pressure = match exec["local_memory_pressure_limit"].as_str() {
            Some("off") => None,
            Some("warning") => Some(Pressure::Warning),
            _ => Some(Pressure::Critical),
        };
        Self {
            pressure,
            load: exec["local_load_limit"].as_f64(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GuardReason {
    MemoryPressure,
    Load,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Guard {
    pub reason: GuardReason,
    pub detail: String,
    pub machine: Value,
}

impl Guard {
    pub fn code(&self) -> &'static str {
        match self.reason {
            GuardReason::MemoryPressure => "machine_memory_pressure",
            GuardReason::Load => "machine_load",
        }
    }
}

/// `formatLoad`: one decimal, no trailing `.0`.
pub fn format_load(n: f64) -> String {
    let rounded = (n * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{rounded:.0}")
    } else {
        rounded.to_string()
    }
}

/// Whether a new local task may start now: `None` is open.
pub fn machine_guard(limits: &Limits, signals: &Signals) -> Option<Guard> {
    if let (Some(limit), Some(pressure)) = (limits.pressure, signals.memory_pressure)
        && pressure.rank() >= limit.rank()
    {
        return Some(Guard {
            reason: GuardReason::MemoryPressure,
            detail: format!("memory pressure {}", pressure.name()),
            machine: json!({"memoryPressure": pressure.name(), "memoryPressureLimit": limit.name()}),
        });
    }
    if let (Some(max), Some(load)) = (limits.load, signals.load_per_core)
        && load > max
    {
        return Some(Guard {
            reason: GuardReason::Load,
            detail: format!(
                "load {}/core over limit {}",
                format_load(load),
                format_load(max)
            ),
            machine: json!({"loadPerCore": load, "loadLimit": max}),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    struct Fixed(Option<i64>, Option<(f64, usize)>);
    impl MachineReaders for Fixed {
        fn pressure(&self) -> Option<i64> {
            self.0
        }
        fn load(&self) -> Option<(f64, usize)> {
            self.1
        }
    }

    fn limits(p: Option<Pressure>, load: Option<f64>) -> Limits {
        Limits { pressure: p, load }
    }

    #[test]
    fn pressure_holds_at_the_limit_and_above() {
        let l = limits(Some(Pressure::Critical), None);
        let s = |level| sample(&Fixed(Some(level), None));
        assert!(machine_guard(&l, &s(2)).is_none());
        let guard = machine_guard(&l, &s(4)).expect("held");
        assert_eq!(guard.code(), "machine_memory_pressure");
        assert_eq!(guard.detail, "memory pressure critical");
        assert_eq!(
            guard.machine,
            json!({"memoryPressure": "critical", "memoryPressureLimit": "critical"})
        );
        let warn = limits(Some(Pressure::Warning), None);
        assert!(machine_guard(&warn, &s(2)).is_some());
        assert!(machine_guard(&limits(None, None), &s(4)).is_none());
    }

    #[test]
    fn load_is_per_core_and_rounded() {
        let l = limits(None, Some(1.5));
        let signals = sample(&Fixed(None, Some((13.0, 8))));
        assert_eq!(signals.load_per_core, Some(1.63));
        let guard = machine_guard(&l, &signals).expect("held");
        assert_eq!(guard.code(), "machine_load");
        assert_eq!(guard.detail, "load 1.6/core over limit 1.5");
        assert!(machine_guard(&l, &sample(&Fixed(None, Some((12.0, 8))))).is_none());
        assert_eq!(format_load(2.0), "2");
    }

    #[test]
    fn missing_signals_leave_the_guard_open() {
        let l = limits(Some(Pressure::Warning), Some(0.1));
        assert!(machine_guard(&l, &sample(&Fixed(None, None))).is_none());
        assert!(machine_guard(&l, &sample(&Fixed(Some(3), Some((1.0, 0))))).is_none());
    }

    #[test]
    fn memory_is_checked_before_load() {
        let l = limits(Some(Pressure::Critical), Some(0.1));
        let signals = sample(&Fixed(Some(4), Some((9.0, 1))));
        assert_eq!(
            machine_guard(&l, &signals).map(|g| g.code()),
            Some("machine_memory_pressure")
        );
    }

    #[test]
    fn limits_read_the_execution_section() {
        let s = json!({"execution": {"local_memory_pressure_limit": "off", "local_load_limit": 2}});
        assert_eq!(Limits::from_strategy(&s), limits(None, Some(2.0)));
        assert_eq!(
            Limits::from_strategy(&json!({})),
            limits(Some(Pressure::Critical), None)
        );
    }
}
