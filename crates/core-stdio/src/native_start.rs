//! macOS signed-app start of the TypeScript core. The HTTP serve door supplies
//! the implementation; this crate only starts the child through the seam.
#[cfg(target_os = "macos")]
use std::io;
#[cfg(target_os = "macos")]
use tokio::{
    process::{Child, Command},
    task::JoinHandle,
};

/// Starts one Core generation under the signed paired-app channel.
#[cfg(target_os = "macos")]
pub trait NativeStart: Send + Sync {
    fn start(&self, command: &mut Command, secrets: Vec<u8>)
    -> io::Result<(Child, JoinHandle<()>)>;
}
