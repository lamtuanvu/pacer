//! Port of `src/session/recording.ts` (`Recording` class) over `pacer-screen`.
use crate::{
    files::{Checkpoint, atomic_replace_with},
    framing::{LogHeader, encode_header, encode_record},
    plain::PlainText,
    recording,
};
use pacer_screen::Screen;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub struct Recording {
    dir: PathBuf,
    screen: Screen,
    transcript: PlainText,
    size: u64,
    enabled: bool,
    started_at: f64,
    cap: u64,
    pub generation: u64,
    pub output_offset: u64,
}

impl Recording {
    pub fn create(dir: &Path, cap_bytes: Option<u64>, now: f64) -> Self {
        let mut rec = Self {
            dir: dir.to_path_buf(),
            screen: Screen::new(120, 40),
            transcript: PlainText::new(),
            size: 0,
            enabled: true,
            started_at: now,
            cap: cap_bytes.unwrap_or(8 * 1024 * 1024),
            generation: 0,
            output_offset: 0,
        };
        rec.new_log();
        rec.checkpoint();
        rec
    }

    pub fn disable(&mut self) {
        self.enabled = false;
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn screen(&self) -> &Screen {
        &self.screen
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A full disk must disable recording, never terminate the session host.
    fn disk(&mut self, action: impl FnOnce(&Path) -> io::Result<()>) {
        if self.enabled && action(&self.dir).is_err() {
            self.enabled = false;
        }
    }

    fn new_log(&mut self) {
        let header = LogHeader {
            cols: self.screen.cols() as u32,
            rows: self.screen.rows() as u32,
            started_at: self.started_at,
            generation: u32::try_from(self.generation).unwrap_or(u32::MAX),
            output_offset: Some(self.output_offset),
        };
        let Ok(bytes) = encode_header(&header) else {
            self.enabled = false;
            return;
        };
        self.disk(|dir| write_private(&dir.join("session.log"), &bytes));
        self.size = bytes.len() as u64;
    }

    pub fn checkpoint(&mut self) {
        if !self.enabled {
            return;
        }
        let Ok(bytes) = serde_json::to_vec(&self.snapshot()) else {
            self.enabled = false;
            return;
        };
        self.disk(|dir| {
            atomic_replace_with(&dir.join("session.ckpt"), |file| file.write_all(&bytes))
        });
    }

    fn record(&mut self, kind: u8, data: &[u8], now: f64) {
        let frame = encode_record(kind, (now - self.started_at) * 1000.0, data);
        self.disk(|dir| append_private(&dir.join("session.log"), &frame));
        self.size = self.size.saturating_add(frame.len() as u64);
        if self.size >= self.cap && self.transcript.at_boundary() {
            self.checkpoint();
            self.disk(|dir| fs::rename(dir.join("session.log"), dir.join("session.log.1")));
            self.generation = self.generation.saturating_add(1);
            self.new_log();
        }
    }

    pub fn output(&mut self, data: &[u8], now: f64) -> Vec<String> {
        if data.is_empty() {
            return Vec::new();
        }
        self.screen.write(data);
        self.output_offset = self.output_offset.saturating_add(data.len() as u64);
        let replies = self.screen.take_replies();
        let plain = self.transcript.push(data);
        self.record(1, data, now);
        if !plain.is_empty() {
            self.disk(|dir| append_private(&dir.join("stdout"), plain.as_bytes()));
        }
        replies
    }

    /// Resume only when the complete requested suffix still exists in retained generations.
    pub fn since(&self, from: u64) -> Option<Vec<Vec<u8>>> {
        recording::since(&self.dir, from, self.output_offset)
    }

    pub fn resize(&mut self, cols: u16, rows: u16, now: f64) {
        self.screen.resize(cols as usize, rows as usize);
        let mut bytes = [0u8; 4];
        bytes[..2].copy_from_slice(&cols.to_be_bytes());
        bytes[2..].copy_from_slice(&rows.to_be_bytes());
        self.record(2, &bytes, now);
    }

    pub fn marker(&mut self, event: &str, label: &str, now: f64) {
        if let Ok(bytes) =
            serde_json::to_vec(&serde_json::json!({ "event": event, "label": label }))
        {
            self.record(3, &bytes, now);
        } else {
            self.enabled = false;
        }
    }

    pub fn snapshot(&self) -> Checkpoint {
        Checkpoint {
            generation: self.generation,
            output_offset: self.output_offset,
            cols: self.screen.cols() as u32,
            rows: self.screen.rows() as u32,
            scrollback_ansi: String::new(),
            screen_ansi: self.screen.replay(),
            modes: serde_json::Map::new(),
            extra: serde_json::Map::new(),
        }
    }

    pub fn close(&mut self) {
        let tail = self.transcript.flush();
        if !tail.is_empty() {
            self.disk(|dir| append_private(&dir.join("stdout"), tail.as_bytes()));
        }
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)
}

fn append_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)
}
