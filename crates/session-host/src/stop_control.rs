//! Private, capability-authenticated stop requests. Only the parent host signals its PTY.
use pacer_foundation::fsutil::write_private;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) struct HostStop {
    dir: PathBuf,
    token: String,
}
impl HostStop {
    pub(crate) fn create(dir: &Path) -> io::Result<Self> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let token = hex::encode(bytes);
        write_private(&dir.join("host.stop.token"), token.as_bytes())?;
        Ok(Self {
            dir: dir.to_owned(),
            token,
        })
    }
    pub(crate) fn requested_grace(&self) -> Option<u64> {
        let request = fs::read(self.dir.join("host.stop.request")).ok()?;
        let (token, grace): (String, u64) = serde_json::from_slice(&request).ok()?;
        (token == self.token).then_some(grace.min(5000))
    }
}

pub(crate) fn request(dir: &Path, grace: u64) -> io::Result<()> {
    let token = fs::read_to_string(dir.join("host.stop.token"))?;
    let request = serde_json::to_vec(&(token, grace.min(5000)))?;
    write_private(&dir.join("host.stop.request"), &request)
}
