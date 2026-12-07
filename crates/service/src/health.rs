use crate::LoopName;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct LoopHealth {
    pub at: f64,
    pub ok: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct HealthSnapshot {
    pub state: String,
    pub restarts: u32,
    #[serde(rename = "startedAt")]
    pub started_at: f64,
    #[serde(rename = "lastError")]
    pub last_error: Option<String>,
    #[serde(rename = "lastHeartbeatAt")]
    pub last_heartbeat_at: f64,
    pub loops: BTreeMap<String, LoopHealth>,
    pub managed: Vec<String>,
}

pub struct Health {
    path: PathBuf,
    inner: Mutex<HealthState>,
}

struct HealthState {
    snapshot: HealthSnapshot,
    last_sig: String,
}

fn now_f64() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn sig(s: &HealthSnapshot) -> String {
    let loops: Vec<(&String, bool)> = s.loops.iter().map(|(k, v)| (k, v.ok)).collect();
    serde_json::json!([s.state, s.restarts, s.last_error, s.managed, loops]).to_string()
}

impl Health {
    pub fn new(pacer_home: &Path, managed: &[LoopName]) -> Self {
        let started = now_f64();
        let snapshot = HealthSnapshot {
            state: "running".to_owned(),
            restarts: 0,
            started_at: started,
            last_error: None,
            last_heartbeat_at: started,
            loops: BTreeMap::new(),
            managed: managed.iter().map(|n| n.as_str().to_owned()).collect(),
        };
        Self {
            path: pacer_home.join("state").join("service-loops.json"),
            inner: Mutex::new(HealthState {
                last_sig: String::new(),
                snapshot,
            }),
        }
    }

    pub fn record_tick(&self, name: LoopName, ok: bool, error: Option<String>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let at = now_f64();
        inner.snapshot.last_heartbeat_at = at;
        inner.snapshot.loops.insert(
            name.as_str().to_owned(),
            LoopHealth { at, ok },
        );
        if let Some(err) = error {
            inner.snapshot.last_error = Some(err);
        }
        let _ = self.flush_locked(&mut inner);
    }

    pub fn mark_stopped(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.snapshot.state = "stopped".to_owned();
        let _ = self.flush_locked(&mut inner);
    }

    fn flush_locked(&self, inner: &mut HealthState) -> io::Result<()> {
        let next = sig(&inner.snapshot);
        if next == inner.last_sig {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
        }
        let bytes = serde_json::to_vec(&inner.snapshot)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = self.path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp, &self.path)?;
        inner.last_sig = next;
        Ok(())
    }

    pub fn snapshot(&self) -> HealthSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot
            .clone()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
