//! Integration-root module wiring for the WP4b mock peer bridge.
//!
//! Pairing, transport, remote session/lease, host endpoint, and mobile client
//! implementations remain owned by the copied WP4b source files.

pub mod host_endpoint;
pub mod mobile_client;
pub mod pairing;
pub mod session;
pub mod transport;
