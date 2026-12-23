//! The private folder of one call (`src/canvas/private-copy.ts`): 0700 folders and 0600 files, because the
//! originals live in pacer's own data, which is never granted. It is named after the process that made it,
//! so one left by a process that was killed is removed by a later call.
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

const PREFIX: &str = "pacer-grant-";
const SWEEP_EVERY: Duration = Duration::from_secs(600);
/// Most the reports of one call may weigh together.
const REPORTS_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// What the service holds about the project a call names.
#[derive(Debug, Default)]
pub struct HostFiles {
    /// The current layout reports of the boards the call concerns.
    pub reports: Vec<PathBuf>,
    /// The approved content hash of each board.
    pub approvals: BTreeMap<String, String>,
}

/// Removes this user's folders in `root` whose process is gone.
pub fn sweep(root: &Path) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let pid = name
            .to_str()
            .and_then(|n| n.strip_prefix(PREFIX)?.split_once('-'))
            .and_then(|(pid, _)| pid.parse::<i32>().ok())
            .filter(|pid| *pid > 0)
            .map(nix::unistd::Pid::from_raw);
        let Some(pid) = pid else { continue };
        let own = fs::symlink_metadata(entry.path())
            .is_ok_and(|m| m.is_dir() && m.uid() == nix::unistd::geteuid().as_raw());
        let gone = nix::sys::signal::kill(pid, None) == Err(nix::errno::Errno::ESRCH);
        if own && gone {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    let mut file = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    io::Write::write_all(&mut file, bytes)
}

impl HostFiles {
    pub(crate) fn copy(&self, project: &str) -> io::Result<tempfile::TempDir> {
        static SWEPT: Mutex<Option<Instant>> = Mutex::new(None);
        let root = fs::canonicalize(std::env::temp_dir())?;
        {
            let mut swept = SWEPT.lock().unwrap_or_else(|e| e.into_inner());
            if swept.is_none_or(|at| at.elapsed() >= SWEEP_EVERY) {
                *swept = Some(Instant::now());
                sweep(&root);
            }
        }
        let dir = tempfile::Builder::new()
            .prefix(&format!("{PREFIX}{}-", std::process::id()))
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&root)?;
        for name in ["reports", "approvals", "built"] {
            let folder = dir.path().join(name);
            fs::create_dir(&folder)?;
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o700))?;
        }
        let (mut bytes, mut n) = (0u64, 0);
        for from in &self.reports {
            // One that was pruned meanwhile is left out.
            let Ok(size) = fs::metadata(from).map(|m| m.len()) else {
                continue;
            };
            if bytes + size > REPORTS_MAX_BYTES {
                continue;
            }
            bytes += size;
            match fs::read(from) {
                Ok(text) => write(&dir.path().join(format!("reports/{n}.json")), &text)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            n += 1;
        }
        let approvals = json!({"v": 1, "project": project, "approvals": self.approvals});
        let path = dir.path().join("approvals/approvals.json");
        write(&path, format!("{approvals}\n").as_bytes())?;
        Ok(dir)
    }
}
