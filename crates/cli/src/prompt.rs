//! TTY readline helpers for the interactive wizards and confirmations
//! (`src/commands/accounts.ts`, `src/commands/plugins.ts`). Non-TTY behavior
//! matches the TypeScript originals exactly: `confirm` returns false without
//! reading a line, and `question`/`hidden` return an error without reading.
//!
//! Reads always go through `/dev/tty` so that a redirected stdin still reaches
//! the controlling terminal, mirroring Node's readline-over-stdin when stdin
//! is the TTY.

use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::process::Command;

/// `confirm` (`src/commands/accounts.ts:73-77`, `src/commands/plugins.ts:19-24`):
/// a non-TTY returns false without writing the prompt or reading a line.
pub fn confirm(question: &str) -> bool {
    if !std::io::stdin().is_terminal() {
        return false;
    }
    match read_line_tty(question, "[y/N] ") {
        Ok(line) => is_yes(&line),
        Err(_) => false,
    }
}

/// `promptArgument` (`src/commands/accounts.ts:80-84`): returns the trimmed
/// answer, or `Err` when stdin is not a terminal (including a closed one).
pub fn question(question: &str) -> io::Result<String> {
    if !std::io::stdin().is_terminal() {
        return Err(not_a_terminal(
            "interactive account/runner setup requires a terminal",
        ));
    }
    read_line_tty(question, "> ")
}

/// `hiddenKey` (`src/commands/accounts.ts:226-232`): masked key input; a
/// non-TTY returns `Err`. Echo is disabled for the duration of the read via
/// `stty` on the controlling terminal, mirroring Node's raw-mode mute.
pub fn hidden(question: &str) -> io::Result<String> {
    if !std::io::stdin().is_terminal() {
        return Err(not_a_terminal("interactive endpoint setup requires a terminal"));
    }
    let mut tty = fs::OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    write_line(&mut tty, &format!("{question}> "))?;
    let _ = stty_tty(&["-echo"]);
    let result = read_line(&mut tty);
    let _ = stty_tty(&["echo"]);
    let _ = write_line(&mut tty, "\n");
    result
}

fn not_a_terminal(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, message)
}

fn is_yes(answer: &str) -> bool {
    let trimmed = answer.trim();
    trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes")
}

fn stty_tty(args: &[&str]) -> io::Result<()> {
    if let Ok(tty) = fs::File::open("/dev/tty") {
        Command::new("stty")
            .args(args)
            .stdin(tty)
            .status()
            .map(|_| ())
    } else {
        Ok(())
    }
}

fn write_line<W: Write>(writer: &mut W, text: &str) -> io::Result<()> {
    writer.write_all(text.as_bytes())?;
    writer.flush()
}

fn read_line_tty(question: &str, suffix: &str) -> io::Result<String> {
    let mut tty = fs::OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    write_line(&mut tty, &format!("{question}{suffix}"))?;
    read_line(&mut tty)
}

fn read_line(reader: &mut impl Read) -> io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF")),
            Ok(1) => {
                if byte[0] == b'\n' {
                    return Ok(String::from_utf8_lossy(&line).into_owned());
                }
                line.push(byte[0]);
            }
            Ok(_) => {}
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_is_false_without_reading_on_non_tty() {
        // `cargo test` runs with stdin not a terminal: confirm returns false
        // with no prompt read attempt.
        assert!(!confirm("continue"));
    }

    #[test]
    fn question_fails_on_closed_stdin() {
        // Non-terminal stdin (including a closed one) must fail without reading.
        let err = question("name").unwrap_err();
        assert!(err.to_string().contains("requires a terminal"));
    }

    #[test]
    fn hidden_fails_on_non_tty() {
        let err = hidden("key").unwrap_err();
        assert!(err.to_string().contains("requires a terminal"));
    }

    #[test]
    fn is_yes_matches_y_and_yes_case_insensitively() {
        assert!(is_yes("y"));
        assert!(is_yes("Y"));
        assert!(is_yes("yes"));
        assert!(is_yes("YES"));
        assert!(!is_yes("n"));
        assert!(!is_yes("yabba"));
        assert!(!is_yes(""));
    }
}