//! The verbs the framework ports itself. The rest of the table runs in `pacer-core` until its piece
//! (C2 to C7, S1.16) ports it.
pub mod agents;
pub mod api;
pub mod delegation;
pub mod help;

pub mod setup;

pub mod open;

pub mod desktop_update;

pub mod strategy;
pub mod accounts;
pub mod executors;
pub mod plugins;
mod prompt;
pub mod runners;
pub mod s2;
pub mod x;
pub mod update;
