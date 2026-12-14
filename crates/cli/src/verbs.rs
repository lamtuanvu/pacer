//! The verbs the framework ports itself. The rest of the table runs in `pacer-core` until its piece
//! (C2 to C7, S1.16) ports it.
pub mod api;
pub mod attach;
pub mod attachment;
pub mod delegation;
pub mod help;
pub mod hosts;
pub mod machines;
pub mod messages;
pub mod question;
pub mod session;
pub mod takeover;
pub mod watch;

pub mod ask;
pub mod run;
