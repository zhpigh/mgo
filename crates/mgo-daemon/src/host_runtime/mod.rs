//! Mock-first host runtime and Device Claim Authority.
//!
//! WP3 owns host-side authority, audit, human brokerage, recovery, and policy
//! hooks. The injected WP1 `PeerBridgePort` remains the only peer state-machine
//! implementation.

pub mod android;
pub mod audit;
pub mod claim;
pub mod harmonyos;
pub mod human;
pub mod ios;
pub mod peer_integration;
pub mod runtime;
pub mod security;
pub mod snapshots;

#[cfg(test)]
mod tests;
