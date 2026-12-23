//! `pacer-interactive` (layer 6): what an agent needs to run in a terminal instead of over its
//! structured protocol. Pure of the runner: the runner places the task, issues its credentials,
//! starts the session host and settles the outcome; this crate says how the agent is started
//! ([`args`], [`agent`], [`reporting`], [`trust`]), when its run ends ([`end`], [`watch`],
//! [`clock`], [`screen`], [`survivor`]) and how a live question is answered ([`answer`]).
//!
//! There are two kinds of run. A *conversation* (`pacer delegate --interactive`) belongs to
//! whoever sits at the terminal: only the agent's exit or a stop ends it. A *reporting* run (a
//! planner turn of an interactive workflow step) works unattended and ends with
//! `pacer report --outcome`.
pub mod agent;
pub mod answer;
pub mod args;
pub mod clock;
pub mod end;
pub mod reporting;
pub mod screen;
pub mod survivor;
pub mod trust;
pub mod watch;

/// How an interactive run ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Conversation,
    Reporting,
}
