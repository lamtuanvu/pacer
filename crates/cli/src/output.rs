//! The CLI write rule (`src/cli.ts:1009-1014`): non-empty streams get a final
//! newline; an empty stream writes nothing; a failed write exits 1.

use std::io::{self, Write};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdResult {
    pub code: i32,
    pub out: String,
    pub err: String,
    pub keep_alive: bool,
}

impl CmdResult {
    pub fn ok(out: impl Into<String>) -> Self {
        Self {
            code: 0,
            out: out.into(),
            ..Self::default()
        }
    }

    pub fn fail(code: i32, err: impl Into<String>) -> Self {
        Self {
            code,
            err: err.into(),
            ..Self::default()
        }
    }
}

fn write_stream<W: Write>(writer: &mut W, text: &str) -> io::Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    if text.ends_with('\n') {
        writer.write_all(text.as_bytes())?;
    } else {
        writer.write_all(text.as_bytes())?;
        writer.write_all(b"\n")?;
    }
    writer.flush()
}

/// Write both streams. Returns the command's exit code, or 1 if a write failed.
pub fn emit_to<O: Write, E: Write>(out: &mut O, err: &mut E, r: &CmdResult) -> i32 {
    if write_stream(out, &r.out).is_err() || write_stream(err, &r.err).is_err() {
        return 1;
    }
    r.code
}

/// `emit` over the real process streams.
pub fn emit(r: &CmdResult) -> i32 {
    emit_to(&mut io::stdout().lock(), &mut io::stderr().lock(), r)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Failing;
    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("closed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn result(out: &str, err: &str) -> CmdResult {
        CmdResult {
            out: out.into(),
            err: err.into(),
            ..CmdResult::default()
        }
    }

    #[test]
    fn appends_one_newline_to_nonempty_output() {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        emit_to(&mut o, &mut e, &result("a", ""));
        assert_eq!(o, b"a\n");
        assert!(e.is_empty());
    }

    #[test]
    fn keeps_an_existing_newline() {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        emit_to(&mut o, &mut e, &result("a\n", "b\n"));
        assert_eq!(o, b"a\n");
        assert_eq!(e, b"b\n");
    }

    #[test]
    fn empty_streams_write_nothing() {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        emit_to(&mut o, &mut e, &result("", ""));
        assert!(o.is_empty() && e.is_empty());
    }

    #[test]
    fn a_failing_writer_exits_one() {
        let mut err = Vec::new();
        assert_eq!(emit_to(&mut Failing, &mut err, &result("a", "")), 1);
        assert_eq!(emit_to(&mut Vec::new(), &mut Failing, &result("", "b")), 1);
    }
}
