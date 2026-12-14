//! Terminal prompts shared by the S2 commands. EOF cancels instead of re-asking.
use crate::{error::CliError, invocation::Invocation};
use std::io::{self, IsTerminal, Read, Write};

pub(super) fn ask(
    inv: &mut Invocation<'_>,
    question: &str,
    what: &str,
) -> Result<String, CliError> {
    if !io::stdin().is_terminal() {
        return Err(CliError::invalid(format!(
            "interactive {what} requires a terminal"
        )));
    }
    read(inv, &format!("{question}> "), what, false)
}
pub(super) fn confirm(inv: &mut Invocation<'_>, question: &str) -> Result<bool, CliError> {
    if !io::stdin().is_terminal() {
        return Ok(false);
    }
    Ok(matches!(
        read(inv, &format!("{question} [y/N] "), "confirmation", false)?
            .to_ascii_lowercase()
            .as_str(),
        "y" | "yes"
    ))
}
struct EchoGuard(nix::sys::termios::Termios);
impl Drop for EchoGuard {
    fn drop(&mut self) {
        let _ =
            nix::sys::termios::tcsetattr(io::stdin(), nix::sys::termios::SetArg::TCSANOW, &self.0);
    }
}
pub(super) fn secret(inv: &mut Invocation<'_>) -> Result<String, CliError> {
    use nix::sys::termios::{self, LocalFlags, SetArg};
    if !io::stdin().is_terminal() {
        return Err(CliError::invalid(
            "interactive endpoint setup requires a terminal",
        ));
    }
    let saved = termios::tcgetattr(io::stdin()).map_err(|e| CliError::invalid(e.to_string()))?;
    let mut muted = saved.clone();
    muted
        .local_flags
        .remove(LocalFlags::ECHO | LocalFlags::ECHONL | LocalFlags::ICANON | LocalFlags::ISIG);
    muted.control_chars[termios::SpecialCharacterIndices::VMIN as usize] = 1;
    muted.control_chars[termios::SpecialCharacterIndices::VTIME as usize] = 0;
    termios::tcsetattr(io::stdin(), SetArg::TCSANOW, &muted)
        .map_err(|e| CliError::invalid(e.to_string()))?;
    let guard = EchoGuard(saved);
    inv.io.flush();
    print!("API key (hidden, empty for none)> ");
    io::stdout()
        .flush()
        .map_err(|e| CliError::invalid(e.to_string()))?;
    let answer = (|| {
        let mut bytes = Vec::new();
        loop {
            let mut byte = [0];
            if io::stdin()
                .read(&mut byte)
                .map_err(|e| CliError::invalid(e.to_string()))?
                == 0
            {
                return Err(CliError::invalid("endpoint setup cancelled: no input"));
            }
            match byte[0] {
                b'\r' | b'\n' => break,
                3 | 4 => return Err(CliError::invalid("endpoint setup cancelled: no input")),
                8 | 127 => {
                    bytes.pop();
                }
                b => bytes.push(b),
            }
            if bytes.len() > 256 * 1024 {
                return Err(CliError::invalid("endpoint key input is over 256 KiB"));
            }
        }
        String::from_utf8(bytes).map_err(|_| CliError::invalid("endpoint key is not UTF-8 text"))
    })();
    drop(guard);
    println!();
    answer
}
fn read(
    inv: &mut Invocation<'_>,
    prompt: &str,
    what: &str,
    secret: bool,
) -> Result<String, CliError> {
    inv.io.flush();
    print!("{prompt}");
    io::stdout()
        .flush()
        .map_err(|e| CliError::invalid(e.to_string()))?;
    let mut answer = String::new();
    if io::stdin()
        .read_line(&mut answer)
        .map_err(|e| CliError::invalid(e.to_string()))?
        == 0
    {
        return Err(CliError::invalid(format!("{what} cancelled: no input")));
    }
    Ok(if secret {
        answer.trim_end_matches(['\r', '\n']).into()
    } else {
        answer.trim().into()
    })
}
