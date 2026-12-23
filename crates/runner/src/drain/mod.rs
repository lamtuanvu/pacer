//! What the drain (`pacer-drain`) and the attempts share: the host both ask, the [`Launcher`] the
//! attempts are, and the managed choice an attempt runs with.
mod classify;
mod host;
mod selected;

pub use host::{DrainHost, LaunchError, Launcher, Resolve};
pub use selected::{Selected, selected};
