//! Host runtime library for the WP3 mock-first daemon integration.
//!
//! This crate surface is intentionally additive. The WP1 `PeerBridgePort` is
//! consumed by `host_runtime::peer_integration`; pairing, transport, remote
//! session/lease, and endpoint lifecycle implementations remain out of scope.

pub mod desktop_runtime;
pub mod host_runtime;
pub mod http;
pub mod phone_api;
