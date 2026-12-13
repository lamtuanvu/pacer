//! Fail-closed process evidence for supervised session signalling.
use std::{fs, io, path::Path, process::Command};

/// `ps lstart` is the platform process birth identity (as in the process layer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub parent: i32,
    pub group: i32,
    pub birth: String,
}
impl Evidence {
    pub fn parse(text: &str) -> Option<Self> {
        let mut fields = text.split_whitespace();
        let parent = fields.next()?.parse().ok()?;
        let group = fields.next()?.parse().ok()?;
        let birth = fields.collect::<Vec<_>>().join(" ");
        (!birth.is_empty()).then_some(Self {
            parent,
            group,
            birth,
        })
    }
    pub fn read(pid: i32) -> io::Result<Self> {
        let output = Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "ppid=,pgid=,lstart="])
            .env("LC_ALL", "C")
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other("process identity unavailable"));
        }
        Self::parse(&String::from_utf8_lossy(&output.stdout))
            .ok_or_else(|| io::Error::other("invalid process identity"))
    }
    pub fn save(&self, path: &Path) -> io::Result<()> {
        crate::files::atomic_replace_with(path, |file| {
            use std::io::Write;
            write!(file, "{} {} {}", self.parent, self.group, self.birth)
        })
    }
    pub fn load(path: &Path) -> io::Result<Self> {
        Self::parse(&fs::read_to_string(path)?)
            .ok_or_else(|| io::Error::other("invalid saved process identity"))
    }
}

/// Re-read immediately before every signal. Never adopt a stale numeric PID.
pub fn verify_child(dir: &Path, pid: i32, host: i32) -> io::Result<()> {
    let saved = Evidence::load(&dir.join("child.identity"))?;
    let current = Evidence::read(pid)?;
    if saved != current || current.parent != host {
        return Err(io::Error::other(
            "child identity changed; refusing to signal",
        ));
    }
    Ok(())
}
