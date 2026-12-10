//! `protocol.jsonl`: every message in either direction, one JSON line each.
//!
//! The wrapper is the only writer. A line is written with a single `write`
//! (so it is in the page cache when `append` returns) and `fdatasync`ed at
//! most every 200 ms. A crash can leave one torn last line; readers skip it
//! and count it. Folds are checkpointed every 10,000 lines.

use crate::driver::{AgentDriver, AgentEvent, Dir, DriverState, JournalLine};
use crate::launch::create_new_private;
use pacer_foundation::fsutil::write_private;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const FILE: &str = "protocol.jsonl";
pub const CKPT: &str = "fold.ckpt";
pub const CKPT_EVERY: u64 = 10_000;
const SYNC_EVERY: Duration = Duration::from_millis(200);

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Returned by [`Journal::append`] when the cap would be exceeded.
#[derive(Debug, PartialEq)]
pub enum Append {
    Written(JournalLine),
    Full,
}

pub struct Journal {
    file: File,
    seq: u64,
    bytes: u64,
    cap: u64,
    last_sync: Instant,
    dirty: bool,
}

impl Journal {
    /// A fresh journal (0600, exclusive create).
    pub fn create(dir: &Path, cap: u64) -> std::io::Result<Self> {
        Ok(Self {
            file: create_new_private(&dir.join(FILE))?,
            seq: 0,
            bytes: 0,
            cap,
            last_sync: Instant::now(),
            dirty: false,
        })
    }

    pub fn last_seq(&self) -> u64 {
        self.seq
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Append one message. Past the cap nothing is written and the caller
    /// must fail the attempt (`protocol_journal_full`).
    pub fn append(&mut self, dir: Dir, msg: Value) -> std::io::Result<Append> {
        let line = JournalLine {
            seq: self.seq + 1,
            dir,
            at: now_ms(),
            msg,
        };
        let mut bytes = serde_json::to_vec(&line)?;
        bytes.push(b'\n');
        if self.bytes + bytes.len() as u64 > self.cap {
            return Ok(Append::Full);
        }
        self.file.write_all(&bytes)?;
        self.seq = line.seq;
        self.bytes += bytes.len() as u64;
        self.dirty = true;
        self.maybe_sync();
        Ok(Append::Written(line))
    }

    /// `fdatasync` if anything is unsynced and 200 ms have passed.
    pub fn maybe_sync(&mut self) {
        if self.dirty && self.last_sync.elapsed() >= SYNC_EVERY {
            self.sync();
        }
    }

    pub fn sync(&mut self) {
        let _ = self.file.sync_data();
        self.last_sync = Instant::now();
        self.dirty = false;
    }
}

/// The result of reading a journal.
#[derive(Debug, Default)]
pub struct Read {
    pub lines: Vec<JournalLine>,
    /// Lines that were not valid journal lines (a torn tail, or damage).
    pub torn: u32,
}

/// Read lines with `seq >= from_seq`. Unparseable lines (a torn last line)
/// are skipped and counted; so are lines whose seq does not advance.
pub fn read_from(dir: &Path, from_seq: u64) -> std::io::Result<Read> {
    let mut out = Read::default();
    let mut torn = 0;
    each_from(
        dir,
        from_seq,
        &mut |line| {
            out.lines.push(line);
            true
        },
        &mut torn,
    )?;
    out.torn = torn;
    Ok(out)
}

/// Stream lines with `seq >= from_seq` to `on_line`, which returns false to
/// stop. Nothing is held in memory.
pub fn each_from(
    dir: &Path,
    from_seq: u64,
    on_line: &mut dyn FnMut(JournalLine) -> bool,
    torn: &mut u32,
) -> std::io::Result<()> {
    let reader = match File::open(dir.join(FILE)) {
        Ok(f) => BufReader::new(f),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    scan(reader, from_seq, on_line, torn)?;
    Ok(())
}

fn scan(
    mut reader: impl BufRead,
    from_seq: u64,
    on_line: &mut dyn FnMut(JournalLine) -> bool,
    torn: &mut u32,
) -> std::io::Result<u64> {
    let mut last = 0u64;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            return Ok(last);
        }
        let complete = buf.last() == Some(&b'\n');
        let parsed = if complete {
            serde_json::from_slice::<JournalLine>(&buf).ok()
        } else {
            None
        };
        match parsed {
            Some(line) if line.seq > last => {
                last = line.seq;
                if line.seq >= from_seq && !on_line(line) {
                    return Ok(last);
                }
            }
            _ => *torn += 1,
        }
    }
}

/// An incremental reader over the live journal, for replay in chunks.
pub struct Reader {
    inner: BufReader<File>,
    last: u64,
    from_seq: u64,
}

impl Reader {
    pub fn open(dir: &Path, from_seq: u64) -> std::io::Result<Option<Self>> {
        match File::open(dir.join(FILE)) {
            Ok(f) => Ok(Some(Self {
                inner: BufReader::new(f),
                last: 0,
                from_seq,
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The next line with `seq >= from_seq`; `None` at the end of what is
    /// written so far. Damaged lines are skipped.
    pub fn next_line(&mut self) -> std::io::Result<Option<JournalLine>> {
        let mut buf = Vec::new();
        loop {
            buf.clear();
            if self.inner.read_until(b'\n', &mut buf)? == 0 {
                return Ok(None);
            }
            if buf.last() != Some(&b'\n') {
                return Ok(None);
            }
            match serde_json::from_slice::<JournalLine>(&buf) {
                Ok(line) if line.seq > self.last => {
                    self.last = line.seq;
                    if line.seq >= self.from_seq {
                        return Ok(Some(line));
                    }
                }
                _ => {}
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    seq: u64,
    /// Byte offset of the first line after `seq`.
    offset: u64,
    state: DriverState,
}

/// The fold of a whole journal.
#[derive(Debug)]
pub struct Folded {
    /// Events from lines after the checkpoint only.
    pub events: Vec<AgentEvent>,
    pub state: DriverState,
    pub last_seq: u64,
    /// `journal_torn`: lines skipped.
    pub torn: u32,
    /// Lines passed to `decode` in this call (at most 10,000 with a checkpoint).
    pub replayed: u64,
}

fn load_checkpoint(dir: &Path, file_len: u64) -> Option<Checkpoint> {
    let ckpt: Checkpoint = pacer_foundation::fsutil::read_json(&dir.join(CKPT))?;
    (ckpt.offset <= file_len).then_some(ckpt)
}

/// Fold the journal through `driver.decode`, resuming from `fold.ckpt` and
/// writing a new one every 10,000 lines. A checkpoint that does not line up
/// with the file (a different journal, a truncation) is ignored.
pub fn fold(dir: &Path, driver: &dyn AgentDriver) -> std::io::Result<Folded> {
    let path: PathBuf = dir.join(FILE);
    let mut file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Folded {
                events: vec![],
                state: DriverState::default(),
                last_seq: 0,
                torn: 0,
                replayed: 0,
            });
        }
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    let mut state = DriverState::default();
    let mut base_seq = 0u64;
    let mut offset = 0u64;
    if let Some(ckpt) = load_checkpoint(dir, len) {
        // The line at `offset` must be seq + 1, or the checkpoint is foreign.
        file.seek(SeekFrom::Start(ckpt.offset))?;
        let mut probe = BufReader::new(&mut file);
        let mut first = String::new();
        probe.read_line(&mut first)?;
        let fits = first.is_empty()
            || serde_json::from_str::<JournalLine>(&first).is_ok_and(|l| l.seq == ckpt.seq + 1);
        if fits {
            (base_seq, offset, state) = (ckpt.seq, ckpt.offset, ckpt.state);
        }
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut reader = BufReader::new(file);
    let mut out = Folded {
        events: vec![],
        state,
        last_seq: base_seq,
        torn: 0,
        replayed: 0,
    };
    let mut pos = offset;
    let mut buf = Vec::new();
    let mut since_ckpt = 0u64;
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        let complete = buf.last() == Some(&b'\n');
        let line = complete
            .then(|| serde_json::from_slice::<JournalLine>(&buf).ok())
            .flatten()
            .filter(|l| l.seq > out.last_seq);
        let Some(line) = line else {
            out.torn += 1;
            pos += n as u64;
            continue;
        };
        pos += n as u64;
        out.events.extend(driver.decode(&line, &mut out.state));
        out.last_seq = line.seq;
        out.replayed += 1;
        since_ckpt += 1;
        if since_ckpt >= CKPT_EVERY {
            write_checkpoint(dir, out.last_seq, pos, &out.state);
            since_ckpt = 0;
        }
    }
    Ok(out)
}

fn write_checkpoint(dir: &Path, seq: u64, offset: u64, state: &DriverState) {
    let ckpt = Checkpoint {
        seq,
        offset,
        state: state.clone(),
    };
    if let Ok(bytes) = serde_json::to_vec(&ckpt) {
        let _ = write_private(&dir.join(CKPT), &bytes);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn append_numbers_lines_and_respects_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = Journal::create(dir.path(), 400).unwrap();
        let a = j.append(Dir::In, json!({"a": 1})).unwrap();
        assert!(matches!(a, Append::Written(ref l) if l.seq == 1));
        j.append(Dir::Out, json!({"b": "x".repeat(100)})).unwrap();
        let mut full = false;
        for _ in 0..10 {
            if j.append(Dir::Out, json!({"c": "y".repeat(100)})).unwrap() == Append::Full {
                full = true;
                break;
            }
        }
        assert!(full);
        assert!(j.bytes() <= 400);
        let read = read_from(dir.path(), 2).unwrap();
        assert_eq!(read.lines[0].seq, 2);
        assert_eq!(read.torn, 0);
    }

    #[test]
    fn a_torn_last_line_is_skipped_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = Journal::create(dir.path(), u64::MAX).unwrap();
        j.append(Dir::In, json!({"a": 1})).unwrap();
        j.append(Dir::Out, json!({"b": 2})).unwrap();
        let path = dir.path().join(FILE);
        let len = std::fs::metadata(&path).unwrap().len();
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_len(len - 5).unwrap();
        let read = read_from(dir.path(), 0).unwrap();
        assert_eq!(read.lines.len(), 1);
        assert_eq!(read.torn, 1);
    }

    #[test]
    fn mode_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        Journal::create(dir.path(), 10).unwrap();
        let mode = std::fs::metadata(dir.path().join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
