//! The verbs the framework ports itself. The rest of the table runs in `pacer-core` until its piece
//! (C2 to C7, S1.16) ports it.
pub mod agents;
pub mod api;
pub mod attach;
pub mod attachment;
pub mod canvas;
pub mod delegation;
pub mod doctor_check;
pub mod help;

pub mod setup;

pub mod open;

pub mod desktop_update;

pub mod accounts;
pub mod executors;
pub mod hosts;
pub mod machines;
pub mod messages;
pub mod plugins;
mod prompt;
pub mod question;
pub mod runners;
pub mod s2;
pub mod session;
pub mod store;
pub mod strategy;
pub mod takeover;
pub mod update;
pub mod watch;
pub mod x;

pub mod ask;
pub mod run;
