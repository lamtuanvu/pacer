//! Session host runtime: PTY child, viewer socket hub, socket paths, pipe relay, and run directories.
pub mod attach;
pub mod hook;
pub mod host;
pub mod hub;
pub mod pipe;
pub mod pty;
mod pty_reader;
mod pty_writer;
pub mod report_dest;
pub mod run_dir;
pub mod socket;
pub mod type_in;

mod stop_control;

mod pipe_host;

mod cleanup;
mod legacy;
