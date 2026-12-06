//! Integration-root module wiring for the WP4b peer bridge.
//!
//! Pairing, transport, remote session/lease, host endpoint, and mobile client
//! implementations remain owned by the copied WP4b source files.
//!
//! The transport module now contains a real loopback socket transport and a
//! real ChaCha20-Poly1305 provider alongside the original deterministic
//! fixtures. The frozen WP1 `PeerBridgePort` contract is untouched.

pub mod host_endpoint;
pub mod mobile_client;
pub mod pairing;
pub mod session;
pub mod transport;
