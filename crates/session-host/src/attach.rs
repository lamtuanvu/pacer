//! Native attach client (`src/session/attach.ts`); replay is implemented first for parity tests.
use pacer_sessions::{
    recording::read_recording,
    viewer::{EXIT, OUTPUT, SNAPSHOT, render_session_frame},
};
use std::{
    io::{self, Write},
    path::Path,
};

#[derive(Clone, Debug, Default)]
pub struct AttachOptions {
    pub replay: bool,
    pub attempt: Option<u64>,
    pub control: bool,
    pub force: bool,
    pub read_only: bool,
}

pub async fn attach_session(
    dir: &Path,
    options: AttachOptions,
    _label: &str,
) -> io::Result<i32> {
    if !options.replay {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "live native attach is implemented in B10-5; use replay for offline logs",
        ));
    }
    replay_session(dir, &mut io::stdout(), &mut io::stderr())?;
    Ok(0)
}

pub fn replay_session(
    dir: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> io::Result<()> {
    let read = read_recording(dir, None).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if let Some(checkpoint) = read.checkpoint {
        let data = serde_json::to_vec(&checkpoint).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        render_session_frame(SNAPSHOT, &data, stdout, stderr)?;
    }
    for frame in read.frames {
        if frame.kind == OUTPUT {
            render_session_frame(OUTPUT, &frame.data, stdout, stderr)?;
        }
        if frame.kind == EXIT && render_session_frame(EXIT, &frame.data, stdout, stderr)? {
            break;
        }
    }
    Ok(())
}