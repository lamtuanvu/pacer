#![allow(clippy::result_large_err)] // CoreError is part of the host seam API by value.

//! `pacer-runner` (layer 7): what runs a reserved task.
//!
//! `pacer-drain` picks queued tasks in launch order, routes each one, reserves a slot for it
//! atomically and hands the reserved task to an attempt launcher (S1.9a). The attempt
//! itself (write-ahead steps 2 to 5, supervision, outcome) is here (S1.9b), behind the
//! [`drain::Launcher`] seam.
pub(crate) mod activity;
pub mod answer;
pub mod attempt;
pub mod drain;
pub mod steer;
pub mod supervise;
