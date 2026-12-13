//! Native LAN discovery (`discovery.set`, `discovery.respond`, `discovery.list`,
//! `discovery.network.*`), the current-network probe, the radio's config and observation
//! calls, and the pairing hand-over seam that `pacer-server` assembles into its registry.
pub mod discovery_ops;
pub mod handover;
pub mod network;
pub mod network_ops;
pub mod policy;
pub mod radio;
pub mod sanitize;
