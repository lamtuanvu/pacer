//! PTY child spawning and I/O handles over `portable-pty`.
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    path::Path,
};

pub use portable_pty::{ChildKiller, ExitStatus};

pub struct PtyChild {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

pub struct PtyMaster {
    master: Box<dyn MasterPty + Send>,
}

impl PtyMaster {
    pub fn try_clone_reader(&self) -> io::Result<Box<dyn Read + Send>> {
        self.master.try_clone_reader().map_err(io::Error::other)
    }

    pub fn take_writer(&self) -> io::Result<Box<dyn Write + Send>> {
        self.master.take_writer().map_err(io::Error::other)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(io::Error::other)
    }
}

/// Spawn `argv` inside a newly allocated PTY with working directory `cwd` and environment `env`.
/// Defaults `TERM` to `xterm-256color` when `env` does not supply it, and closes the slave fd in the
/// parent immediately after spawn so master reads observe EOF on child exit.
pub fn spawn<S, K, V, I>(
    argv: &[S],
    cwd: &Path,
    env: I,
    cols: u16,
    rows: u16,
) -> io::Result<PtyChild>
where
    S: AsRef<OsStr>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
    I: IntoIterator<Item = (K, V)>,
{
    if argv.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "argv must not be empty",
        ));
    }
    if !cwd.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("working directory does not exist: {}", cwd.display()),
        ));
    }

    let args: Vec<OsString> = argv.iter().map(|s| s.as_ref().to_os_string()).collect();
    let mut cmd = CommandBuilder::from_argv(args);
    cmd.cwd(cwd);
    cmd.env_clear();

    let mut has_term = false;
    for (k, v) in env {
        let key = k.as_ref();
        if key == OsStr::new("TERM") {
            has_term = true;
        }
        cmd.env(key, v.as_ref());
    }
    if !has_term {
        cmd.env("TERM", "xterm-256color");
    }

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(io::Error::other)?;

    let child = pair.slave.spawn_command(cmd).map_err(io::Error::other)?;
    drop(pair.slave);
    let killer = child.clone_killer();

    Ok(PtyChild {
        master: pair.master,
        child,
        killer,
    })
}

impl PtyChild {
    pub fn try_clone_reader(&self) -> io::Result<Box<dyn Read + Send>> {
        self.master.try_clone_reader().map_err(io::Error::other)
    }

    pub fn take_writer(&self) -> io::Result<Box<dyn Write + Send>> {
        self.master.take_writer().map_err(io::Error::other)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(io::Error::other)
    }

    pub fn get_size(&self) -> io::Result<(u16, u16)> {
        let size = self.master.get_size().map_err(io::Error::other)?;
        Ok((size.cols, size.rows))
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }

    pub fn kill(&mut self) -> io::Result<()> {
        self.child.kill()
    }

    pub fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        self.killer.clone_killer()
    }

    pub fn into_parts(
        self,
    ) -> (
        PtyMaster,
        Box<dyn portable_pty::Child + Send + Sync>,
        Box<dyn ChildKiller + Send + Sync>,
    ) {
        (
            PtyMaster {
                master: self.master,
            },
            self.child,
            self.killer,
        )
    }
}
