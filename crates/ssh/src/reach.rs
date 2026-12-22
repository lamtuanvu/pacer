//! Host reachability for routing (`src/remote/eligibility.ts`): the `cache/hosts.json` reading
//! with its 60 s freshness, the probe, and the exclusion text routing shows.

use crate::{host::SshHost, target::HostTarget};
use pacer_foundation::{Ctx, ctx::unix_now, fsutil};
use pacer_routing::support::HostRunner;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::PathBuf};

/// A reading older than this is probed again.
pub const FRESH_SECONDS: f64 = 60.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub target: String,
    pub at: f64,
    pub reachable: bool,
    pub failures: u64,
}

/// `sha256(JSON.stringify([alias, ssh]))`: a changed alias or target invalidates a reading.
pub fn target_key(alias: &str, ssh: &str) -> String {
    let text = json!([alias, ssh]).to_string();
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn cache_file(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("cache").join("hosts.json")
}

fn parse(value: &Value) -> Option<Reading> {
    Some(Reading {
        target: value["target"].as_str()?.to_owned(),
        at: value["at"].as_f64().filter(|n| n.is_finite())?,
        reachable: value["reachable"].as_bool()?,
        failures: value["failures"].as_u64().unwrap_or(0),
    })
}

/// The stored reading for this alias and target, if it names the same target.
pub fn read_reachability(ctx: &Ctx, alias: &str, ssh: &str) -> Option<Reading> {
    let all: Value = fsutil::read_json(&cache_file(ctx))?;
    let reading = parse(all.get(alias)?)?;
    (reading.target == target_key(alias, ssh)).then_some(reading)
}

fn fresh(reading: &Reading, now: f64) -> bool {
    now >= reading.at && now - reading.at < FRESH_SECONDS
}

/// Store a reading; a failure bumps the count of consecutive failures. A cache that cannot be
/// written never stops routing.
pub fn record_reachability(ctx: &Ctx, alias: &str, ssh: &str, ok: bool, now: f64) -> Reading {
    // One writer at a time in this process: parallel probes must not lose each other's readings.
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writer = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let file = cache_file(ctx);
    let mut disk: Map<String, Value> = fsutil::read_json::<Value>(&file)
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let key = target_key(alias, ssh);
    let previous = disk
        .get(alias)
        .and_then(parse)
        .filter(|p| p.target == key)
        .map_or(0, |p| p.failures);
    let reading = Reading {
        target: key,
        at: now,
        reachable: ok,
        failures: if ok { 0 } else { previous + 1 },
    };
    disk.insert(
        alias.to_owned(),
        json!({"target": reading.target, "at": reading.at, "reachable": reading.reachable, "failures": reading.failures}),
    );
    let _ = fsutil::write_json_atomic(&file, &Value::Object(disk));
    reading
}

struct Entry {
    ssh: String,
    paused: bool,
}

/// Routing's view of the configured hosts. `exclusion` answers from the cached reading when it
/// is fresh and otherwise probes the host (up to 15 s) and records the result, so a caller on an
/// async runtime calls it from a blocking thread.
pub struct SshHosts {
    ctx: Ctx,
    host: SshHost,
    hosts: HashMap<String, Entry>,
}

impl SshHosts {
    /// `strategy_hosts` is the `hosts` map of the loaded strategy.
    pub fn new(ctx: &Ctx, strategy_hosts: &Value) -> Self {
        let hosts = strategy_hosts
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(alias, cfg)| {
                Some((
                    alias.clone(),
                    Entry {
                        ssh: cfg["ssh"].as_str()?.to_owned(),
                        paused: cfg["paused"].as_bool().unwrap_or(false),
                    },
                ))
            })
            .collect();
        Self {
            ctx: ctx.clone(),
            host: SshHost::new(ctx),
            hosts,
        }
    }

    /// Probe now, bypassing the cache, and record the reading.
    pub fn probe(&self, alias: &str) -> Option<Reading> {
        let entry = self.hosts.get(alias)?;
        // `probeHosts`: with an SSH plugin off nothing is probed or recorded; the host reads unreachable.
        if pacer_plugin_ops::bundled::ssh_unavailable_reason(&self.ctx).is_some() {
            return Some(Reading {
                target: target_key(alias, &entry.ssh),
                at: unix_now(),
                reachable: false,
                failures: read_reachability(&self.ctx, alias, &entry.ssh).map_or(0, |r| r.failures),
            });
        }
        let up = HostTarget::new(alias, &entry.ssh).is_ok_and(|t| self.host.reachable(&t));
        Some(record_reachability(
            &self.ctx,
            alias,
            &entry.ssh,
            up,
            unix_now(),
        ))
    }

    /// Probe the given hosts side by side; paused or unknown aliases are skipped.
    pub fn probe_all(&self, aliases: &[&str]) -> Vec<(String, Reading)> {
        std::thread::scope(|scope| {
            let jobs: Vec<_> = aliases
                .iter()
                .filter(|a| self.hosts.get(**a).is_some_and(|e| !e.paused))
                .map(|a| scope.spawn(move || self.probe(a).map(|r| ((*a).to_owned(), r))))
                .collect();
            jobs.into_iter()
                .filter_map(|j| j.join().ok().flatten())
                .collect()
        })
    }

    fn reachable(&self, alias: &str, entry: &Entry) -> bool {
        let now = unix_now();
        if let Some(reading) =
            read_reachability(&self.ctx, alias, &entry.ssh).filter(|r| fresh(r, now))
        {
            return reading.reachable;
        }
        self.probe(alias).is_some_and(|r| r.reachable)
    }
}

impl HostRunner for SshHosts {
    fn exclusion(&self, alias: &str) -> Option<String> {
        let Some(entry) = self.hosts.get(alias) else {
            return Some(format!("unknown host {alias}"));
        };
        if entry.paused {
            return Some(format!("{alias} paused"));
        }
        // A healthy cached target does not authorize routing after its plugin is disabled.
        if let Some(reason) = pacer_plugin_ops::bundled::ssh_unavailable_reason(&self.ctx) {
            return Some(reason);
        }
        if self.reachable(alias, entry) {
            None
        } else {
            Some(format!("host {alias} unreachable"))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_target_key_is_the_hash_of_the_json_pair() {
        // sha256 of `["box","dev@box"]`.
        let key = target_key("box", "dev@box");
        assert_eq!(key.len(), 64);
        assert_ne!(key, target_key("box", "other"));
    }

    #[test]
    fn parallel_recordings_keep_every_alias() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            tmp.path().into(),
            tmp.path().join(".pacer"),
            HashMap::new(),
            0.0,
        );
        std::thread::scope(|s| {
            for i in 0..16 {
                let ctx = &ctx;
                s.spawn(move || record_reachability(ctx, &format!("h{i}"), "t", true, 1.0));
            }
        });
        let all: Value = fsutil::read_json(&cache_file(&ctx)).unwrap();
        assert_eq!(all.as_object().unwrap().len(), 16);
    }

    #[test]
    fn failures_count_up_and_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            tmp.path().into(),
            tmp.path().join(".pacer"),
            HashMap::new(),
            0.0,
        );
        let a = record_reachability(&ctx, "box", "dev@box", false, 10.0);
        let b = record_reachability(&ctx, "box", "dev@box", false, 20.0);
        assert_eq!((a.failures, b.failures), (1, 2));
        assert_eq!(
            read_reachability(&ctx, "box", "dev@box").unwrap().failures,
            2
        );
        assert!(read_reachability(&ctx, "box", "elsewhere").is_none());
        assert_eq!(
            record_reachability(&ctx, "box", "dev@box", true, 30.0).failures,
            0
        );
        assert!(fresh(&b, 70.0) && !fresh(&b, 80.0) && !fresh(&b, 19.0));
    }
}
