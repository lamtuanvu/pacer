//! Fault-injection loops for the acceptance harness. Compiled only with the `test-seams`
//! feature, so a release build has neither the loop nor the variable that configures it.
//!
//! `PACER_TEST_SEAM_PROBE` registers one loop named `probe`, configured by comma-separated
//! `key=value` pairs:
//! - `panic=N`: the first N ticks panic;
//! - `hang=S`: the first tick sleeps S seconds and ignores cancellation;
//! - `every_ms=N` (default 200) and `deadline_ms=N` (default 1000).
use crate::contract::{Loop, LoopError, LoopName, Schedule, StopPhase, TickCx, TickReport};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

pub const PROBE_ENV: &str = "PACER_TEST_SEAM_PROBE";

pub struct Probe {
    panics: AtomicU64,
    hang: Duration,
    every: Duration,
    deadline: Duration,
    ticks: AtomicU64,
}

impl Probe {
    /// Parses the spec; unknown keys and bad numbers are ignored.
    pub fn parse(spec: &str) -> Self {
        let mut probe = Self {
            panics: AtomicU64::new(0),
            hang: Duration::ZERO,
            every: Duration::from_millis(200),
            deadline: Duration::from_secs(1),
            ticks: AtomicU64::new(0),
        };
        for (key, value) in spec.split(',').filter_map(|pair| pair.split_once('=')) {
            let Ok(number) = value.trim().parse::<u64>() else {
                continue;
            };
            match key.trim() {
                "panic" => probe.panics = AtomicU64::new(number),
                "hang" => probe.hang = Duration::from_secs(number),
                "every_ms" => probe.every = Duration::from_millis(number),
                "deadline_ms" => probe.deadline = Duration::from_millis(number),
                _ => {}
            }
        }
        probe
    }
}

impl Loop for Probe {
    fn name(&self) -> LoopName {
        LoopName::new("probe")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(self.every)
            .deadline(self.deadline)
            .phase(StopPhase::Intake)
    }
    fn tick(&self, _cx: &TickCx) -> Result<TickReport, LoopError> {
        let tick = self.ticks.fetch_add(1, Ordering::SeqCst);
        if self
            .panics
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            panic!("seam: probe panics");
        }
        if tick == 0 && !self.hang.is_zero() {
            std::thread::sleep(self.hang);
        }
        Ok(TickReport::done())
    }
}

/// The probe the environment asks for, if any.
pub fn probe_from_env() -> Option<Arc<dyn Loop>> {
    let spec = std::env::var(PROBE_ENV).ok()?;
    Some(Arc::new(Probe::parse(&spec)))
}
