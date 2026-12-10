//! The `test-seams` stand-in for the multicast socket (`PACER_TEST_DISCOVERY_LINK=<dir>`): packets
//! the radio sends are appended to `<dir>/sent.log` as hex lines, and packets "heard" are the files
//! `<dir>/in/<seq>-<a.b.c.d>-<port>.pkt`, taken in name order and removed once read. A build with
//! this feature never opens a real socket (see `system_opener`).
use pacer_mdns::Transport;
use std::{
    fs,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddrV4},
    path::PathBuf,
    time::Duration,
};

pub(super) struct FileLink {
    dir: PathBuf,
}

impl FileLink {
    pub(super) fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn next(&self) -> Option<(PathBuf, SocketAddrV4)> {
        let mut names: Vec<PathBuf> = fs::read_dir(self.dir.join("in"))
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "pkt"))
            .collect();
        names.sort();
        let path = names.into_iter().next()?;
        let stem = path.file_stem()?.to_str()?.to_owned();
        let mut parts = stem.splitn(3, '-');
        let (_seq, ip, port) = (parts.next()?, parts.next()?, parts.next()?);
        let source = SocketAddrV4::new(ip.parse::<Ipv4Addr>().ok()?, port.parse().ok()?);
        Some((path, source))
    }
}

impl Transport for FileLink {
    fn send(&self, packet: &[u8]) -> io::Result<()> {
        let mut log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("sent.log"))?;
        let hex: String = packet.iter().map(|b| format!("{b:02x}")).collect();
        writeln!(log, "{hex}")
    }

    fn recv(&self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(usize, SocketAddrV4)>> {
        let Some((path, source)) = self.next() else {
            std::thread::sleep(timeout.min(Duration::from_millis(25)));
            return Ok(None);
        };
        let bytes = fs::read(&path)?;
        let _ = fs::remove_file(&path);
        let n = bytes.len().min(buf.len());
        buf[..n].copy_from_slice(&bytes[..n]);
        // A packet longer than the buffer reads as oversized and is dropped by the responder.
        Ok(Some((
            if bytes.len() > buf.len() {
                buf.len()
            } else {
                n
            },
            source,
        )))
    }
}
