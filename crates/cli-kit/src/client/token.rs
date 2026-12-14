//! The operator token file. The service creates it 0600 and repairs the mode at start (SEC-7). The
//! client uses a file that is owned by the caller and not writable by group or others, warns once
//! when it is readable by them, and refuses anything else: no request, no in-process fallback
//! (a fallback would run with the owner's full authority and no token).
use crate::error::CliError;
use pacer_foundation::api::Code;
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

/// The result of looking at the token file.
pub enum Token {
    Usable {
        token: String,
        warning: Option<String>,
    },
    /// No file, an empty file or one that cannot be read: nothing to authenticate with.
    Absent,
}

/// ECMAScript `trim`, as the service applies when it writes the token.
fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

pub fn unsafe_file(path: &Path) -> CliError {
    let mut error = CliError::new(Code::NotAllowed, "token file is not safe to use").hint(format!(
        "{} must be owned by you and not writable by others; run pacer service restart to replace it with a fresh private file, or run chmod 600 on it if only its mode is wrong",
        path.display()
    ));
    error.exit = Some(2);
    error
}

pub fn read(path: &Path) -> Result<Token, CliError> {
    // O_NONBLOCK keeps a FIFO planted at this path from hanging the command; O_NOFOLLOW refuses a link.
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(open_flags())
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Token::Absent),
        Err(error) if error.raw_os_error() == Some(nix::errno::Errno::ELOOP as i32) => {
            return Err(unsafe_file(path));
        }
        Err(_) => return Ok(Token::Absent),
    };
    let meta = file.metadata().map_err(|_| unsafe_file(path))?;
    if !meta.is_file() || meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o022 != 0
    {
        return Err(unsafe_file(path));
    }
    let mut text = String::new();
    if file.take(4096).read_to_string(&mut text).is_err() {
        return Ok(Token::Absent);
    }
    let token = trim(&text).to_owned();
    if token.is_empty() {
        return Ok(Token::Absent);
    }
    let warning = (meta.mode() & 0o044 != 0)
        .then(|| "pacer: token file is group or world readable; run chmod 600".to_owned());
    Ok(Token::Usable { token, warning })
}

/// `O_NOFOLLOW | O_NONBLOCK`.
fn open_flags() -> i32 {
    (nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits()
}
